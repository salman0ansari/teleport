//! Only cross the UI boundary with the data required to render the panels.
//! No paths, capabilities or network addresses enter the activity database.
use crate::{Desktop, Stage};
use gpui::Context;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use teleport_state::{Direction, History, Transfer};
use tokio::sync::oneshot;

#[derive(Clone)]
pub enum Ledger {
    App,
    #[cfg(test)]
    Temporary(std::path::PathBuf),
}

impl Ledger {
    fn open(&self) -> Option<History> {
        match self {
            Self::App => History::open().ok(),
            #[cfg(test)]
            Self::Temporary(path) => History::at(path).ok(),
        }
    }

    pub fn list(&self, clear: bool) -> Option<Vec<Transfer>> {
        let history = self.open()?;
        if clear {
            history.clear().ok()?;
        }
        history.list(100).ok()
    }

    pub async fn received(self, files: u64, bytes: u64) -> bool {
        tokio::task::spawn_blocking(move || {
            self.open()
                .is_some_and(|h| h.record(Direction::Received, files, bytes).is_ok())
        })
        .await
        .unwrap_or(false)
    }
}

#[derive(Default)]
pub enum Activity {
    #[default]
    Idle,
    Loading,
    Rows(Vec<Transfer>),
    Unavailable,
}

#[derive(Default)]
pub enum Nearby {
    #[default]
    Idle,
    Searching,
    Found(Vec<String>),
    Unavailable,
}

// The application never accepts a connection based on a discovery result.
// An ID is just a random, short-lived label that can be compared in person.
pub fn alias(id: &str) -> String {
    format!("Teleport · {}", id.chars().take(8).collect::<String>())
}

pub fn age(timestamp: i64) -> String {
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
        .saturating_sub(timestamp.max(0) as u64);
    match seconds {
        0..60 => "Just now".to_owned(),
        60..3600 => format!("{} min ago", seconds / 60),
        3600..86400 => format!("{} h ago", seconds / 3600),
        _ => format!("{} d ago", seconds / 86400),
    }
}

#[derive(Default)]
pub enum Presence {
    #[default]
    Hidden,
    Starting,
    Visible(String),
    Stopping,
    Unavailable,
}

#[derive(Default)]
pub struct Local {
    pub activity: Activity,
    pub confirm_clear: bool,
    pub nearby: Nearby,
    pub presence: Presence,
    // Drop closes the blocking worker's receiver, even on window close.
    stop: Option<oneshot::Sender<()>>,
}

impl Local {
    pub fn hide(&mut self) {
        if self.stop.take().is_some() {
            self.presence = Presence::Stopping;
        } else if !matches!(self.presence, Presence::Stopping) {
            self.presence = Presence::Hidden;
        }
    }
}

impl Desktop {
    pub fn load_activity(&mut self, clear: bool, cx: &mut Context<Self>) {
        if matches!(self.local.activity, Activity::Loading) || (clear && !self.local.confirm_clear)
        {
            return;
        }
        self.local.confirm_clear = false;
        self.local.activity = Activity::Loading;
        let work = self.runtime.spawn_blocking(move || Ledger::App.list(clear));
        cx.spawn(async move |this, cx| {
            let result = work.await.ok().flatten();
            let _ = this.update(cx, |this, cx| {
                this.local.activity = result.map(Activity::Rows).unwrap_or(Activity::Unavailable);
                cx.notify();
            });
        })
        .detach();
    }

    /// Only called by the explicit search button. One bounded query at a time.
    pub fn search(&mut self, cx: &mut Context<Self>) {
        if matches!(self.local.nearby, Nearby::Searching) {
            return;
        }
        self.local.nearby = Nearby::Searching;
        let work = self.runtime.spawn_blocking(|| {
            teleport_state::discover(Duration::from_secs(3))
                .ok()
                .map(|devices| {
                    devices
                        .iter()
                        .take(64)
                        .map(|d| alias(&d.id))
                        .collect::<Vec<_>>()
                })
        });
        cx.spawn(async move |this, cx| {
            let result = work.await.ok().flatten();
            let _ = this.update(cx, |this, cx| {
                this.local.nearby = result.map(Nearby::Found).unwrap_or(Nearby::Unavailable);
                cx.notify();
            });
        })
        .detach();
    }

    /// A live share is necessary but not sufficient: only a button click can
    /// start publishing. There is at most one guard, including during teardown.
    pub fn visibility(&mut self, cx: &mut Context<Self>) {
        let Stage::Sharing { port, .. } = self.stage else {
            return;
        };
        match self.local.presence {
            Presence::Visible(_) | Presence::Starting => return self.local.hide(),
            Presence::Stopping => return,
            Presence::Hidden | Presence::Unavailable => {}
        }
        let Some(port) = port else {
            self.local.presence = Presence::Unavailable;
            return;
        };
        self.local.presence = Presence::Starting;
        let (stop, mut rx) = oneshot::channel();
        self.local.stop = Some(stop);
        let (started, ready) = oneshot::channel();
        // Both creating and dropping Announcement can block on mDNS. Keep
        // its entire lifetime off the GPUI event loop and Tokio I/O threads.
        let worker = self.runtime.spawn_blocking(move || {
            if started.is_closed()
                || !matches!(rx.try_recv(), Err(oneshot::error::TryRecvError::Empty))
            {
                return;
            }
            if let Ok(guard) = teleport_state::announce(port) {
                if started.send(alias(guard.id())).is_ok() {
                    let _ = rx.blocking_recv();
                }
                drop(guard);
            }
        });
        cx.spawn(async move |this, cx| {
            if let Ok(label) = ready.await {
                let _ = this.update(cx, |this, cx| {
                    if matches!(this.local.presence, Presence::Starting) {
                        this.local.presence = Presence::Visible(label);
                        cx.notify();
                    }
                });
            }
            let _ = worker.await;
            let _ = this.update(cx, |this, cx| {
                this.local.presence = if this.local.stop.take().is_some() {
                    Presence::Unavailable
                } else {
                    Presence::Hidden
                };
                cx.notify();
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_by_default() {
        let local = Local::default();
        assert!(matches!(local.nearby, Nearby::Idle));
        assert!(matches!(local.presence, Presence::Hidden));
        assert!(local.stop.is_none());
        assert_eq!(alias("12345678abcd"), "Teleport · 12345678");
    }

    #[tokio::test]
    async fn clear_removes_records_not_files() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("unrelated");
        std::fs::write(&file, b"existing").unwrap();
        let ledger = Ledger::Temporary(dir.path().join("state"));
        assert!(ledger.clone().received(2, 1024).await);
        let rows = ledger.list(false).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].direction, Direction::Received);
        assert_eq!((rows[0].files, rows[0].bytes), (2, 1024));
        assert!(ledger.list(true).unwrap().is_empty());
        assert_eq!(std::fs::read(&file).unwrap(), b"existing");
    }
}
