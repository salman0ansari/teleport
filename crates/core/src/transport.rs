use crate::{
    Options, Summary,
    manifest::{Export, MAX_MANIFEST, matches_hash, summarize},
};
use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use iroh::{
    Endpoint, EndpointAddr, RelayMode, TransportAddr,
    endpoint::{Connection, RecvStream, SendStream, presets},
};
use serde::{Deserialize, Serialize};
use std::{net::IpAddr, path::PathBuf, sync::Arc, time::Duration};
use subtle::ConstantTimeEq;
use tokio::{
    sync::{Mutex, Semaphore},
    task::{JoinHandle, JoinSet, spawn_blocking},
    time::{Instant, sleep, sleep_until, timeout},
};

const ALPN: &[u8] = b"teleport/1";
const MAX_PEERS: usize = 32;
const MAX_TICKET: usize = 8192;
const HANDSHAKE: Duration = Duration::from_secs(15);
const MANIFEST: u32 = u32::MAX;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Ticket {
    address: EndpointAddr,
    key: String,
    digest: String,
}
fn local(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(v) => v.is_private() || v.is_loopback() || v.is_link_local(),
        IpAddr::V6(v) => v.is_unique_local() || v.is_loopback() || v.is_unicast_link_local(),
    }
}
fn restrict(addr: &mut EndpointAddr, local_only: bool) -> Result<()> {
    let relays = RelayMode::Default.relay_map();
    addr.addrs.retain(|a| match a {
        TransportAddr::Ip(v) => {
            v.port() != 0
                && !v.ip().is_unspecified()
                && !v.ip().is_multicast()
                && (!local_only || local(v.ip()))
        }
        TransportAddr::Relay(url) => !local_only && relays.contains(url),
        _ => false,
    });
    ensure!(
        !addr.addrs.is_empty(),
        "no usable peer address; check local-only setting"
    );
    Ok(())
}
async fn endpoint(local_only: bool) -> Result<Endpoint> {
    // Minimal + explicit relays, not public DNS publication of the endpoint.
    Ok(Endpoint::builder(presets::Minimal)
        .relay_mode(if local_only {
            RelayMode::Disabled
        } else {
            RelayMode::Default
        })
        .alpns(vec![ALPN.to_vec()])
        .bind()
        .await?)
}

pub struct Share {
    /// Keep private: possession authorizes reading the whole selection.
    pub ticket: String,
    pub summary: Summary,
    endpoint: Endpoint,
    task: JoinHandle<()>,
}
impl Share {
    /// Local IPv4 UDP socket for optional mDNS presence. Neither this port nor
    /// the announcement authorizes a transfer; the private ticket is required.
    pub fn udp_port(&self) -> Option<u16> {
        if self.endpoint.is_closed() {
            return None;
        }
        self.endpoint
            .bound_sockets()
            .into_iter()
            .find(|addr| addr.is_ipv4() && addr.port() != 0)
            .map(|addr| addr.port())
    }

    /// Multi-receiver: remains open until expiry or explicit closure.
    pub async fn wait(&self) -> Result<()> {
        self.endpoint.closed().await;
        Ok(())
    }
    pub async fn close(&self) {
        self.endpoint.close().await;
    }
}
impl Drop for Share {
    fn drop(&mut self) {
        self.task.abort();
    }
}
pub(crate) fn random_key() -> Result<[u8; 32]> {
    let mut key = [0; 32];
    getrandom::fill(&mut key).map_err(|_| anyhow::anyhow!("system entropy unavailable"))?;
    Ok(key)
}

/// A shared budget across concurrent streams. A single initial burst up to
/// one 64 KiB write (sender) or one chunk (receiver) is allowed.
pub(crate) struct Pacer {
    rate: Option<u64>,
    next: Mutex<Instant>,
}
impl Pacer {
    pub fn new(rate: Option<u64>) -> Self {
        Self {
            rate,
            next: Mutex::new(Instant::now()),
        }
    }
    pub async fn charge(&self, bytes: usize) {
        if let Some(rate) = self.rate {
            let mut next = self.next.lock().await;
            sleep_until(*next).await;
            *next = Instant::now() + Duration::from_secs_f64(bytes as f64 / rate as f64);
        }
    }
}
struct Server {
    export: Arc<Export>,
    manifest: Vec<u8>,
    key: [u8; 32],
    permits: Semaphore,
    pace: Pacer,
}
pub async fn share(paths: Vec<PathBuf>, options: Options) -> Result<Share> {
    options.validate()?;
    let (export, summary, manifest) = spawn_blocking(move || -> Result<_> {
        let export = Export::prepare(paths)?;
        let summary = summarize(&export.entries)?;
        let manifest = serde_json::to_vec(&export.entries)?;
        ensure!(manifest.len() <= MAX_MANIFEST, "manifest is too large");
        Ok((Arc::new(export), summary, manifest))
    })
    .await??;
    let key = random_key()?;
    let ep = endpoint(options.local_only).await?;
    if !options.local_only {
        // A missing relay must not prevent direct LAN transfers.
        let _ = timeout(Duration::from_secs(5), ep.online()).await;
    }
    let mut address = ep.addr();
    for _ in 0..40 {
        if address.ip_addrs().next().is_some() {
            break;
        }
        sleep(Duration::from_millis(25)).await;
        address = ep.addr();
    }
    if address.ip_addrs().next().is_none() {
        for mut socket in ep.bound_sockets() {
            if socket.ip().is_unspecified() {
                socket.set_ip(if socket.is_ipv4() {
                    std::net::Ipv4Addr::LOCALHOST.into()
                } else {
                    std::net::Ipv6Addr::LOCALHOST.into()
                });
            }
            address.addrs.insert(TransportAddr::Ip(socket));
        }
    }
    restrict(&mut address, options.local_only)?;
    let data = Ticket {
        address,
        key: URL_SAFE_NO_PAD.encode(key),
        digest: blake3::hash(&manifest).to_hex().to_string(),
    };
    let ticket = format!("tp1_{}", URL_SAFE_NO_PAD.encode(serde_json::to_vec(&data)?));
    ensure!(
        ticket.len() <= MAX_TICKET,
        "too many network interfaces for ticket"
    );
    let server = Arc::new(Server {
        export,
        manifest,
        key,
        permits: Semaphore::new(options.parallelism),
        pace: Pacer::new(options.limit_bps),
    });
    let endpoint = ep.clone();
    let task = tokio::spawn(async move {
        let mut peers = JoinSet::new();
        let expiry = sleep(options.expires);
        tokio::pin!(expiry);
        loop {
            tokio::select! {
                biased;
                _ = &mut expiry => break,
                _ = peers.join_next(), if !peers.is_empty() => {},
                incoming = ep.accept(), if peers.len() < MAX_PEERS => {
                    let Some(incoming) = incoming else { break };
                    let server = server.clone();
                    peers.spawn(async move {
                        if let Ok(Ok(connection)) = timeout(HANDSHAKE, incoming.into_future()).await {
                            serve(connection, server).await;
                        }
                    });
                }
                _ = ep.closed() => break,
            }
        }
        peers.abort_all();
        ep.close().await;
    });
    Ok(Share {
        ticket,
        summary,
        endpoint,
        task,
    })
}

async fn serve(conn: Connection, server: Arc<Server>) {
    // Admit the connection to the parallel worker pool only after a
    // successful authenticated manifest request.
    let Ok(Ok(stream)) = timeout(HANDSHAKE, conn.accept_bi()).await else {
        return;
    };
    if server.clone().respond(stream, true).await.is_err() {
        return;
    }
    let mut requests = JoinSet::new();
    loop {
        tokio::select! {
            _ = requests.join_next(), if !requests.is_empty() => {},
            stream = conn.accept_bi(), if requests.len() < 16 => {
                let Ok(stream) = stream else { break };
                requests.spawn(server.clone().respond(stream, false));
            }
            _ = conn.closed() => break,
        }
    }
}

impl Server {
    async fn respond(
        self: Arc<Self>,
        (mut send, mut recv): (SendStream, RecvStream),
        first: bool,
    ) -> Result<()> {
        let request = timeout(HANDSHAKE, recv.read_to_end(40)).await??;
        ensure!(
            request.len() == 40 && bool::from(self.key.ct_eq(&request[..32])),
            "not authorized"
        );
        let index = u32::from_be_bytes(request[32..36].try_into()?);
        let chunk = u32::from_be_bytes(request[36..40].try_into()?);
        ensure!(first == (index == MANIFEST), "incorrect request order");
        let _permit = self.permits.acquire().await?;
        if first {
            timeout(HANDSHAKE, send.write_all(&self.manifest)).await??;
        } else {
            let files = self.export.clone();
            let buf = spawn_blocking(move || files.read(index as usize, chunk as usize)).await??;
            for block in buf.chunks(65536) {
                self.pace.charge(block.len()).await;
                timeout(HANDSHAKE, send.write_all(block)).await??;
            }
        }
        send.finish()?;
        Ok(())
    }
}

pub(crate) struct Peer {
    pub ep: Endpoint,
    conn: Connection,
    key: [u8; 32],
}
impl Peer {
    pub async fn connect(token: &str, local_only: bool) -> Result<(Self, Vec<u8>)> {
        ensure!(token.len() <= MAX_TICKET, "invalid ticket length");
        let bytes = URL_SAFE_NO_PAD.decode(
            token
                .strip_prefix("tp1_")
                .context("expected a tp1_ transfer ticket")?,
        )?;
        let mut ticket: Ticket =
            serde_json::from_slice(&bytes).map_err(|_| anyhow::anyhow!("invalid ticket"))?;
        restrict(&mut ticket.address, local_only)?;
        let key = URL_SAFE_NO_PAD
            .decode(ticket.key)?
            .try_into()
            .map_err(|_| anyhow::anyhow!("invalid ticket key"))?;
        let ep = endpoint(local_only).await?;
        let conn = timeout(Duration::from_secs(30), ep.connect(ticket.address, ALPN))
            .await
            .context("sender did not respond")??;
        let peer = Self { ep, conn, key };
        let bytes = peer
            .fetch(MANIFEST, 0, MAX_MANIFEST)
            .await
            .context("could not authenticate share or fetch manifest")?;
        ensure!(
            matches_hash(&bytes, &ticket.digest),
            "manifest integrity check failed"
        );
        Ok((peer, bytes))
    }
    pub async fn fetch(&self, index: u32, n: u32, limit: usize) -> Result<Vec<u8>> {
        let mut request = [0u8; 40];
        request[..32].copy_from_slice(&self.key);
        request[32..36].copy_from_slice(&index.to_be_bytes());
        request[36..].copy_from_slice(&n.to_be_bytes());
        let (mut send, mut recv) = timeout(HANDSHAKE, self.conn.open_bi()).await??;
        send.write_all(&request).await?;
        send.finish()?;
        Ok(timeout(Duration::from_secs(180), recv.read_to_end(limit))
            .await
            .context("transfer timed out; retry to resume")??)
    }
}
