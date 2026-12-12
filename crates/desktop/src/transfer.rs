//! The GPUI foreground executor never polls transport I/O. Tokio owns the
//! operation, and a one-value watch channel coalesces fast progress updates.
use std::{path::PathBuf, time::Duration};
use teleport_core::{Options, Progress, Summary, receive, share};
use tokio::{
    runtime::Handle,
    sync::{oneshot, watch},
};

#[derive(Clone, Default)]
pub enum Stage {
    #[default]
    Idle,
    Preparing,
    Sharing {
        ticket: String,
        size: String,
    },
    Receiving {
        completed: u64,
        total: u64,
        reused: u64,
    },
    Done(String),
    Failed(String),
}

impl Stage {
    pub fn busy(&self) -> bool {
        matches!(
            self,
            Self::Preparing | Self::Sharing { .. } | Self::Receiving { .. }
        )
    }
}

pub enum Request {
    Share(Vec<PathBuf>),
    Receive {
        ticket: String,
        destination: PathBuf,
    },
}

pub fn bytes(n: u64) -> String {
    let mut f = n as f64;
    for unit in ["B", "KiB", "MiB", "GiB", "TiB"] {
        if f < 1024. || unit == "TiB" {
            return if unit == "B" {
                format!("{n} B")
            } else {
                format!("{f:.1} {unit}")
            };
        }
        f /= 1024.;
    }
    unreachable!()
}

fn describe(summary: &Summary) -> String {
    let noun = if summary.files == 1 { "file" } else { "files" };
    format!("{} {noun} · {}", summary.files, bytes(summary.bytes))
}

// Treat the ticket as a bearer capability. Never include it in messages or
// render it in full on screen. The core performs the cryptographic validation.
pub fn clipboard_ticket(raw: &str) -> Option<String> {
    let value = raw.trim();
    let payload = value.strip_prefix("tp1_")?;
    (!payload.is_empty()
        && value.len() <= 8192
        && payload
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_'))
    .then(|| value.to_owned())
}

fn failure(e: impl std::fmt::Display) -> Stage {
    let error = e.to_string();
    if error.contains("tp1_") {
        Stage::Failed("Invalid or expired ticket. Ask the sender for a new one.".into())
    } else {
        Stage::Failed(
            error
                .chars()
                .filter(|c| !c.is_control())
                .take(200)
                .collect(),
        )
    }
}

pub struct Job {
    // Dropping this sender also cancels the worker when the window closes.
    pub cancel: oneshot::Sender<()>,
    pub events: watch::Receiver<Stage>,
}

pub fn start(runtime: &Handle, request: Request, local_only: bool, expires: Duration) -> Job {
    let (tx, events) = watch::channel(Stage::Preparing);
    let (cancel, mut cancelled) = oneshot::channel::<()>();
    runtime.spawn(async move {
        let options = Options {
            local_only,
            expires,
            ..Options::default()
        };
        let outcome = match request {
            Request::Share(paths) => {
                let offer = tokio::select! {
                    biased;
                    _ = &mut cancelled => return,
                    result = share(paths, options) => result,
                };
                match offer {
                    Ok(offer) => {
                        let size = describe(&offer.summary);
                        tx.send_replace(Stage::Sharing {
                            ticket: offer.ticket.clone(),
                            size: size.clone(),
                        });
                        let result = tokio::select! {
                            biased;
                            _ = &mut cancelled => {
                                offer.close().await;
                                return;
                            },
                            result = offer.wait() => result,
                        };
                        offer.close().await;
                        match result {
                            Ok(()) => Stage::Done(size),
                            Err(e) => failure(e),
                        }
                    }
                    Err(e) => failure(e),
                }
            }
            Request::Receive {
                ticket,
                destination,
            } => {
                let progress_tx = tx.clone();
                let progress = move |p: Progress| {
                    progress_tx.send_replace(Stage::Receiving {
                        completed: p.completed,
                        total: p.total,
                        reused: p.reused,
                    });
                };
                tokio::select! {
                    biased;
                    _ = &mut cancelled => return,
                    result = receive(&ticket, destination, options, progress) => match result {
                        Ok(summary) => Stage::Done(describe(&summary)),
                        Err(e) => failure(e),
                    }
                }
            }
        };
        tx.send_replace(outcome);
    });
    Job { cancel, events }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ticket_clipboard_is_opt_in_trimmed_and_bounded() {
        assert_eq!(
            clipboard_ticket("  tp1_AB-c_12\r\n").as_deref(),
            Some("tp1_AB-c_12")
        );
        for bad in [
            "",
            "tp1_",
            "tp1_secret x",
            "https://example.org",
            "tp1_abc=",
        ] {
            assert!(clipboard_ticket(bad).is_none());
        }
        assert!(clipboard_ticket(&format!("tp1_{}", "A".repeat(8193))).is_none());
        let Stage::Failed(msg) = failure("bad input: tp1_super_secret") else {
            panic!()
        };
        assert!(!msg.contains("super_secret"));
    }

    #[test]
    fn human_units_use_binary_thresholds() {
        assert_eq!(bytes(1023), "1023 B");
        assert_eq!(bytes(1536), "1.5 KiB");
        assert_eq!(bytes(1024 * 1024), "1.0 MiB");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn desktop_jobs_share_receive_and_cancel_on_loopback() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("note.txt");
        let out = dir.path().join("inbox");
        std::fs::write(&file, b"hello from desktop").unwrap();
        let handle = Handle::current();
        let ttl = Duration::from_secs(60);
        let mut sender = start(&handle, Request::Share(vec![file]), true, ttl);

        tokio::time::timeout(Duration::from_secs(20), async {
            sender.events.changed().await.unwrap();
            let Stage::Sharing { ticket, .. } = sender.events.borrow_and_update().clone() else {
                panic!("no share ticket")
            };
            let ticket = clipboard_ticket(&ticket).unwrap();
            let mut receiver = start(
                &handle,
                Request::Receive {
                    ticket,
                    destination: out.clone(),
                },
                true,
                ttl,
            );
            loop {
                receiver.events.changed().await.unwrap();
                match &*receiver.events.borrow_and_update() {
                    Stage::Receiving {
                        completed, total, ..
                    } => assert!(completed <= total),
                    Stage::Done(_) => break,
                    Stage::Failed(msg) => panic!("receive failed: {msg}"),
                    _ => panic!("unexpected receive phase"),
                }
            }
            assert_eq!(
                std::fs::read(out.join("note.txt")).unwrap(),
                b"hello from desktop"
            );
            sender.cancel.send(()).unwrap();
            assert!(sender.events.changed().await.is_err());
        })
        .await
        .expect("transfer timed out");
    }
}
