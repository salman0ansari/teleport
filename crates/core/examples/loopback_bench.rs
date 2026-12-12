//! Explicit, non-CI benchmark. Two real endpoints on one host, no relay.
//! Usage: cargo run --release -p teleport-core --example loopback_bench -- 256
use anyhow::{Context, Result, ensure};
use std::{
    fs::File,
    io::{self, Write},
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Instant,
};
use teleport_core::{Options, receive, share};
use tempfile::tempdir;

const MIB: u64 = 1 << 20;

/// A deterministic XOF gives each chunk different bytes, so a cache or sparse
/// file optimization can't accidentally turn this into a zero-copy benchmark.
fn fixture(path: &Path, mib: u64) -> Result<blake3::Hash> {
    let mut writer = File::create_new(path)?;
    let mut generator = blake3::Hasher::new();
    generator.update(b"teleport synthetic transfer v1");
    let mut stream = generator.finalize_xof();
    let mut digest = blake3::Hasher::new();
    let mut bytes = vec![0u8; MIB as usize];
    for _ in 0..mib {
        stream.fill(&mut bytes);
        digest.update(&bytes);
        writer.write_all(&bytes)?;
    }
    writer.sync_all()?;
    Ok(digest.finalize())
}

#[tokio::main(worker_threads = 4)]
async fn main() -> Result<()> {
    let mib = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "256".to_owned())
        .parse::<u64>()
        .context("expected MiB count")?;
    ensure!((1..=4096).contains(&mib), "size must be 1–4096 MiB");
    let tmp = tempdir()?;
    let input = tmp.path().join("data.bin");
    let out = tmp.path().join("out");
    let expected = fixture(&input, mib)?;
    let options = Options {
        local_only: true,
        parallelism: 4,
        ..Options::default()
    };
    let started = Instant::now();
    let sender = share(vec![input], options.clone()).await?;
    let prepared = started.elapsed();
    let reused = Arc::new(AtomicU64::new(0));
    let progress_ref = reused.clone();
    let transfer_start = Instant::now();
    let summary = receive(&sender.ticket, out.clone(), options, move |p| {
        progress_ref.store(p.reused, Ordering::Relaxed);
    })
    .await?;
    let transfer = transfer_start.elapsed();
    let total = started.elapsed();
    sender.close().await;
    let mut received = File::open(out.join("data.bin"))?;
    let mut actual = blake3::Hasher::new();
    let len = io::copy(&mut received, &mut actual)?;
    ensure!(
        len == mib * MIB && len == summary.bytes && actual.finalize() == expected,
        "output verification failed"
    );
    ensure!(
        reused.load(Ordering::Relaxed) == 0,
        "unexpected reused chunks"
    );
    println!(
        "same-host direct Iroh QUIC; {} {}; {} logical CPUs; 4 Tokio workers; 4 streams",
        std::env::consts::OS,
        std::env::consts::ARCH,
        std::thread::available_parallelism()?
    );
    println!("bytes={len} reused=0 blake3={expected}");
    println!(
        "prepare={:.3}s receive={:.3}s combined={:.3}s receive_rate={:.2} MiB/s",
        prepared.as_secs_f64(),
        transfer.as_secs_f64(),
        total.as_secs_f64(),
        mib as f64 / transfer.as_secs_f64()
    );
    Ok(())
}
