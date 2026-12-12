//! Two or more independent endpoints, real QUIC with relay and DNS disabled.
//! Tests use only throwaway data inside temporary directories.
use anyhow::Result;
use std::{
    fs,
    sync::{Arc, Mutex},
    time::Duration,
};
use teleport_core::{Options, Progress, receive, share};
use tempfile::tempdir;
use tokio::{sync::Notify, time::timeout};

fn opts() -> Options {
    Options {
        local_only: true,
        ..Options::default()
    }
}
const MIB: usize = 1024 * 1024;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn multiple_receivers_get_exact_files_directories_and_empty_entries() -> Result<()> {
    let t = tempdir()?;
    let root = t.path();
    let source = root.join("folder");
    fs::create_dir_all(source.join("nested/empty"))?;
    fs::write(source.join("nested/hello"), "hello world")?;
    fs::write(source.join("zero"), [])?;
    let big = root.join("binary");
    let data = vec![137; MIB * 2 + 77];
    fs::write(&big, &data)?;
    let sender = share(vec![source, big], opts()).await?;
    assert!(sender.ticket.starts_with("tp1_"));
    assert!(!sender.advertises_relay());
    assert!(!sender.relay_connected());
    let port = sender.udp_port().expect("Iroh binds an IPv4 UDP socket");
    assert_ne!(port, 0);
    assert!(
        std::net::UdpSocket::bind(("0.0.0.0", port)).is_err(),
        "advertised port must be in use"
    );
    assert_eq!(sender.summary.files, 3);
    let a = root.join("out1");
    let b = root.join("out2");
    let (left, right) = tokio::try_join!(
        receive(&sender.ticket, a.clone(), opts(), |_| {}),
        receive(&sender.ticket, b.clone(), opts(), |_| {}),
    )?;
    assert_eq!(left, sender.summary);
    assert_eq!(right, left);
    for dir in [a, b] {
        assert_eq!(fs::read(dir.join("binary"))?, data);
        assert_eq!(fs::read(dir.join("folder/nested/hello"))?, b"hello world");
        assert!(dir.join("folder/nested/empty").is_dir());
        assert_eq!(fs::metadata(dir.join("folder/zero"))?.len(), 0);
        assert!(!dir.join(".teleport-partials").exists());
        fs::write(dir.join("binary"), "existing")?;
        assert!(
            receive(&sender.ticket, dir.clone(), opts(), |_| {})
                .await
                .is_err()
        );
        assert_eq!(fs::read(dir.join("binary"))?, b"existing");
    }
    sender.close().await;
    assert_eq!(sender.udp_port(), None);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn interrupted_transfer_reuses_verified_chunks_after_both_endpoints_restart() -> Result<()> {
    let t = tempdir()?;
    let src = t.path().join("test.bin");
    let target = t.path().join("out");
    let bytes: Vec<u8> = (0..MIB * 4 + 5).map(|i| (i / MIB) as u8).collect();
    fs::write(&src, &bytes)?;
    let first = share(vec![src.clone()], opts()).await?;
    let ticket = first.ticket.clone();
    let notify = Arc::new(Notify::new());
    let signal = notify.clone();
    let output = target.clone();
    let transfer = tokio::spawn(async move {
        let options = Options {
            parallelism: 1,
            limit_bps: Some(MIB as u64),
            ..opts()
        };
        receive(&ticket, output, options, move |p| {
            if p.completed > 0 {
                signal.notify_one();
            }
        })
        .await
    });
    timeout(Duration::from_secs(10), notify.notified()).await?;
    transfer.abort();
    assert!(transfer.await.unwrap_err().is_cancelled());
    first.close().await;
    assert!(!target.join("test.bin").exists());
    assert!(target.join(".teleport-partials").is_dir());

    let second = share(vec![src], opts()).await?;
    assert_ne!(first.ticket, second.ticket);
    let last = Arc::new(Mutex::new(Progress::default()));
    let tracker = last.clone();
    receive(&second.ticket, target.clone(), opts(), move |p| {
        let mut state = tracker.lock().unwrap();
        assert!(p.completed >= state.completed && p.completed <= p.total);
        *state = p;
    })
    .await?;
    let final_state = *last.lock().unwrap();
    assert!(final_state.reused >= MIB as u64);
    assert_eq!(final_state.completed, bytes.len() as u64);
    assert_eq!(fs::read(target.join("test.bin"))?, bytes);
    second.close().await;
    Ok(())
}

#[tokio::test]
async fn refuses_changed_source_and_modifications_to_the_ticket() -> Result<()> {
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
    let t = tempdir()?;
    let source = t.path().join("approved");
    let target = t.path().join("dst");
    fs::write(&source, "okay")?;
    let sender = share(vec![source.clone()], opts()).await?;
    let decoded = URL_SAFE_NO_PAD.decode(&sender.ticket[4..])?;
    for field in ["key", "digest"] {
        let mut ticket: serde_json::Value = serde_json::from_slice(&decoded)?;
        ticket[field] = if field == "key" {
            URL_SAFE_NO_PAD.encode([0; 32])
        } else {
            "0".repeat(64)
        }
        .into();
        let altered = format!(
            "tp1_{}",
            URL_SAFE_NO_PAD.encode(serde_json::to_vec(&ticket)?)
        );
        assert!(
            receive(&altered, target.clone(), opts(), |_| {})
                .await
                .is_err()
        );
        assert!(!target.exists());
    }
    fs::write(source, "nope")?;
    assert!(
        receive(&sender.ticket, target.clone(), opts(), |_| {})
            .await
            .is_err()
    );
    assert!(!target.join("approved").exists());
    sender.close().await;
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn refuses_symlinks_on_either_side() -> Result<()> {
    use std::os::unix::fs::symlink;
    let t = tempdir()?;
    let folder = t.path().join("folder");
    fs::create_dir(&folder)?;
    let hidden = t.path().join("private");
    fs::write(&hidden, b"not selected")?;
    symlink(&hidden, folder.join("link"))?;
    assert!(share(vec![folder.clone()], opts()).await.is_err());
    fs::remove_file(folder.join("link"))?;
    let sender = share(vec![folder], opts()).await?;
    let out = t.path().join("out");
    fs::create_dir(&out)?;
    symlink(t.path(), out.join(".teleport-partials"))?;
    assert!(
        receive(&sender.ticket, out.clone(), opts(), |_| {})
            .await
            .is_err()
    );
    assert!(!out.join("folder").exists());
    sender.close().await;
    Ok(())
}

#[tokio::test]
async fn expires_automatically() -> Result<()> {
    let t = tempdir()?;
    let input = t.path().join("expire");
    fs::write(&input, b"short")?;
    let sender = share(
        vec![input],
        Options {
            expires: Duration::from_millis(100),
            ..opts()
        },
    )
    .await?;
    timeout(Duration::from_secs(5), sender.wait()).await??;
    Ok(())
}
