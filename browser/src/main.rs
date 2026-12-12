//! Opt-in one-file sender. TLS terminates on this process, not an Iroh relay.
mod files;
mod web;

use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use clap::Parser;
use hyper::{server::conn::http1, service::service_fn};
use hyper_util::rt::TokioIo;
use sha2::{Digest, Sha256};
use std::{
    net::{IpAddr, SocketAddr},
    path::PathBuf,
    sync::Arc,
    time::Duration,
};
use tokio::{
    net::TcpListener,
    task::JoinSet,
    time::{Instant, sleep_until, timeout},
};
use tokio_rustls::{
    TlsAcceptor,
    rustls::{
        ServerConfig,
        pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject},
    },
};

const MAX_SIZE: usize = 64 * 1024 * 1024;

#[derive(Parser)]
#[command(about = "Serve one file over direct, trusted HTTPS to a browser. Not an Iroh ticket.")]
struct Args {
    /// Single regular file to snapshot, up to 64 MiB.
    file: PathBuf,
    /// Browser-trusted PEM certificate chain matching --host.
    #[arg(long)]
    cert: PathBuf,
    /// Unencrypted PEM TLS private key. Keep private and outside the share.
    #[arg(long)]
    key: PathBuf,
    /// Write the secret URL to this NEW file in a private folder, never stdout.
    #[arg(long)]
    link_file: PathBuf,
    /// Local listener, using an ephemeral port by default.
    #[arg(long, default_value = "127.0.0.1:0")]
    bind: SocketAddr,
    /// Public-facing DNS name or IPv4 in the certificate, without port or scheme.
    #[arg(long, default_value = "localhost")]
    host: String,
    /// Required for any non-loopback binding or public-facing hostname.
    #[arg(long)]
    allow_network: bool,
    /// Lifetime in seconds (1–900).
    #[arg(long, default_value_t = 300, value_parser = clap::value_parser!(u64).range(1..=900))]
    expires: u64,
}

fn check_host(host: &str, bind: IpAddr, allow_network: bool) -> Result<()> {
    let labels_ok = host.split('.').all(|label| {
        (1..=63).contains(&label.len())
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
    });
    ensure!(
        labels_ok && host.len() <= 253,
        "use a lowercase ASCII host with no scheme, port or path"
    );
    let local_host = host == "localhost" || host.parse::<IpAddr>().is_ok_and(|v| v.is_loopback());
    ensure!(
        allow_network || (bind.is_loopback() && local_host),
        "non-loopback use requires --allow-network"
    );
    ensure!(!bind.is_multicast(), "invalid listener");
    Ok(())
}

fn tls(cert: &[u8], key: &[u8]) -> Result<TlsAcceptor> {
    let chain = CertificateDer::pem_slice_iter(cert).collect::<Result<Vec<_>, _>>()?;
    let key = PrivateKeyDer::from_pem_slice(key)?;
    let mut config = ServerConfig::builder_with_provider(
        tokio_rustls::rustls::crypto::aws_lc_rs::default_provider().into(),
    )
    .with_protocol_versions(&[&tokio_rustls::rustls::version::TLS13])?
    .with_no_client_auth()
    .with_single_cert(chain, key)?;
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(TlsAcceptor::from(Arc::new(config)))
}

#[tokio::main(worker_threads = 2)]
async fn main() -> Result<()> {
    let args = Args::parse();
    check_host(&args.host, args.bind.ip(), args.allow_network)?;
    let mut key = files::read(&args.key, 1024 * 1024, true).context("read private key")?;
    let cert = files::read(&args.cert, 1024 * 1024, false).context("read certificate")?;
    let tls = tls(&cert, &key).context("invalid TLS configuration")?;
    let bytes = files::read(&args.file, MAX_SIZE, false).context("prepare selected file")?;
    ensure!(bytes != key, "refusing to share the TLS key");
    key.fill(0);
    let name = args
        .file
        .file_name()
        .and_then(|s| s.to_str())
        .context("a UTF-8 file name is required")?;
    ensure!(
        !name.chars().any(|c| c.is_control()
            || matches!(c, '/' | '\\' | ':' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
            && name.len() <= 255,
        "unsupported filename"
    );
    let listener = TcpListener::bind(args.bind).await?;
    let port = listener.local_addr()?.port();
    let authority = if port == 443 {
        args.host
    } else {
        format!("{}:{}", args.host, port)
    };
    let mut secret = [0u8; 32];
    getrandom::fill(&mut secret).map_err(|_| anyhow::anyhow!("system entropy unavailable"))?;
    let token = URL_SAFE_NO_PAD.encode(secret);
    let hash = format!("{:x}", Sha256::digest(&bytes));
    let deadline = Instant::now() + Duration::from_secs(args.expires);
    // Secrets stay in the fragment, not HTTP request targets or server logs.
    let url = format!(
        "https://{authority}/#v1.{token}.{hash}.{}.{}",
        bytes.len(),
        URL_SAFE_NO_PAD.encode(name.as_bytes())
    );
    files::write_link(&args.link_file, &url)?;
    drop(url);
    let state = Arc::new(web::State::new(authority, token, bytes, deadline));
    eprintln!(
        "Direct HTTPS ready. Share the private link file securely. One redemption, expires in {}s.",
        args.expires
    );
    let mut clients = JoinSet::new();
    let stop = tokio::signal::ctrl_c();
    tokio::pin!(stop);
    loop {
        tokio::select! {
            biased;
            _ = sleep_until(deadline) => break,
            _ = &mut stop => break,
            _ = clients.join_next(), if !clients.is_empty() => {},
            client = listener.accept(), if clients.len()<24 => {
                let (socket,_) = client?;
                let acceptor = tls.clone();
                let state = state.clone();
                clients.spawn(async move {
                    let Ok(Ok(stream)) = timeout(Duration::from_secs(5),acceptor.accept(socket)).await else {return};
                    let service = service_fn(move |request| {
                        let response = state.respond(&request);
                        async move { Ok::<_,std::convert::Infallible>(response) }
                    });
                    let mut http = http1::Builder::new();
                    http.keep_alive(false).max_buf_size(16*1024);
                    let connection = http.serve_connection(TokioIo::new(stream),service);
                    let _ = timeout(Duration::from_secs(120),connection).await;
                });
            }
        }
    }
    clients.abort_all();
    eprintln!("HTTPS share closed. The saved link can no longer be redeemed.");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn no_remote_binding_without_explicit_consent() {
        let local = "127.0.0.1".parse().unwrap();
        assert!(check_host("localhost", local, false).is_ok());
        assert!(check_host("localhost", "0.0.0.0".parse().unwrap(), false).is_err());
        assert!(check_host("remote.example", local, false).is_err());
        for host in [
            "https://site",
            "a/b",
            "a:443",
            "example#x",
            "name@site",
            "example.",
            "",
        ] {
            assert!(check_host(host, local, true).is_err());
        }
    }
}
