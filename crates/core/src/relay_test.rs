//! A private loopback relay with only a pinned, ephemeral certificate. Neither
//! endpoint can open an IP data path or access the public relay map.
use super::*;
use crate::receive::receive_from;
use iroh::{RelayConfig, RelayUrl};
use iroh_relay::{
    server::{self, CertConfig, RelayUrls, ServerConfig, TlsConfig},
    tls::CaTlsConfig,
};
use std::{
    fs,
    net::{Ipv4Addr, TcpListener},
};
use tempfile::tempdir;

async fn fixture() -> Result<(Network, RelayUrl, server::Server)> {
    let (roots, server_config) = server::testing::self_signed_tls_certs_and_config();
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let url: RelayUrl = format!("https://{}", listener.local_addr()?).parse()?;
    let mut relay = server::RelayConfig::new((Ipv4Addr::LOCALHOST, 0));
    relay.tls = Some(TlsConfig::from_https_listener(
        listener,
        CertConfig::Manual { server_config },
    )?);
    relay.relay_urls = Some(RelayUrls::new([url.clone()])?);
    let mut config = ServerConfig::default();
    config.relay = Some(relay);
    let relay = server::Server::spawn(config).await?;
    let map = RelayConfig::new(url.clone(), None).into();
    let network = Network {
        mode: RelayMode::Custom(map),
        relay_fixture: Some(CaTlsConfig::custom_roots(roots)),
    };
    Ok((network, url, relay))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn relay_only_transfer() -> Result<()> {
    let (network, url, relay) = fixture().await?;
    let dir = tempdir()?;
    let file = dir.path().join("synthetic.bin");
    let mut data = vec![0; 2 * 1024 * 1024 + 123];
    blake3::Hasher::new().finalize_xof().fill(&mut data);
    fs::write(&file, &data)?;
    let options = Options::default();
    let sender = share_on(vec![file], options.clone(), &network).await?;
    ensure!(sender.advertises_relay(), "missing relay hint");
    ensure!(
        sender.relay_connected(),
        "sender not connected to advertised relay"
    );
    ensure!(sender.udp_port().is_none(), "unexpected direct socket");
    let ticket: Ticket = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(&sender.ticket[4..])?)?;
    ensure!(
        ticket.address.ip_addrs().next().is_none(),
        "ticket leaked an IP route"
    );
    ensure!(
        ticket.address.relay_urls().eq([&url]),
        "wrong advertised relay"
    );
    // This untrusted, non-default URL must not pass production address validation.
    ensure!(
        Network::new(false)
            .restrict(&mut ticket.address.clone())
            .is_err(),
        "custom relay trusted by default"
    );
    ensure!(
        Network::new(true)
            .restrict(&mut ticket.address.clone())
            .is_err(),
        "local mode accepted relay"
    );
    let (peer, manifest) = Peer::connect_on(&sender.ticket, &network).await?;
    ensure!(
        peer.ep.bound_sockets().is_empty(),
        "receiver acquired direct sockets"
    );
    {
        let paths = peer.conn.paths();
        ensure!(
            paths
                .iter()
                .any(|path| path.is_selected() && path.is_relay()),
            "not on selected relay path"
        );
        ensure!(
            paths.iter().all(|path| !path.is_ip()),
            "unexpected IP data path"
        );
    }
    let out = dir.path().join("received");
    let received = receive_from(peer, manifest, out.clone(), options, |_| {}).await?;
    ensure!(received == sender.summary, "wrong relay summary");
    ensure!(
        fs::read(out.join("synthetic.bin"))? == data,
        "relayed bytes mismatch"
    );
    sender.close().await;
    relay.shutdown().await?;
    Ok(())
}
