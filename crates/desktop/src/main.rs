//! Native Teleport desktop. Clipboard access is always user-initiated.
mod local;
mod transfer;
mod view;

use gpui::{
    App, Application, Bounds, ClipboardItem, Context, ExternalPaths, FocusHandle, KeyDownEvent,
    PathPromptOptions, TitlebarOptions, Window, WindowBounds, WindowOptions, prelude::*, px, size,
};
use std::{path::PathBuf, time::Duration};
use tokio::{
    runtime::{Builder, Handle},
    sync::oneshot,
};
use transfer::{Job, Request, Stage};

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Share,
    Receive,
    Nearby,
    History,
}

#[derive(Clone, Copy, PartialEq)]
enum Action {
    Switch(Mode),
    Files,
    Folder,
    Destination,
    Paste,
    Reset,
    Start,
    Cancel,
    Copy,
    Network,
    Expiry,
    Reveal,
    Visibility,
    Search,
    Refresh,
    ConfirmClear,
    ClearHistory,
}

struct Desktop {
    runtime: Handle,
    local: local::Local,
    focus: FocusHandle,
    mode: Mode,
    paths: Vec<PathBuf>,
    destination: Option<PathBuf>,
    ticket: Option<String>,
    local_only: bool,
    expiry: usize,
    stage: Stage,
    copied: bool,
    picking: bool,
    cancel: Option<oneshot::Sender<()>>,
    generation: u64,
}

const LIFETIMES: [(&str, u64); 3] = [("15 minutes", 900), ("1 hour", 3600), ("24 hours", 86400)];

impl Desktop {
    fn new(runtime: Handle, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        focus.focus(window);
        Self {
            runtime,
            local: local::Local::default(),
            focus,
            mode: Mode::Share,
            paths: vec![],
            destination: None,
            ticket: None,
            local_only: false,
            expiry: 1,
            stage: Stage::Idle,
            copied: false,
            picking: false,
            cancel: None,
            generation: 0,
        }
    }

    fn select(&mut self, action: Action, cx: &mut Context<Self>) {
        self.picking = true;
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: action == Action::Files,
            directories: action != Action::Files,
            multiple: action == Action::Files,
            prompt: Some(
                if action == Action::Destination {
                    "Save here"
                } else {
                    "Select"
                }
                .into(),
            ),
        });
        cx.spawn(async move |this, cx| {
            let result = paths.await;
            let _ = this.update(cx, |this, cx| {
                this.picking = false;
                match result {
                    Ok(Ok(Some(paths))) if !paths.is_empty() => {
                        if action == Action::Destination {
                            this.destination = paths.into_iter().next();
                        } else {
                            this.paths = paths;
                        }
                        this.stage = Stage::Idle;
                    }
                    Ok(Ok(_)) => {}
                    _ => {
                        this.stage = Stage::Failed(
                            "Cannot open the file picker. Check your desktop portal.".into(),
                        )
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn start(&mut self, cx: &mut Context<Self>) {
        let request = match self.mode {
            Mode::Share if !self.paths.is_empty() => Request::Share(self.paths.clone()),
            Mode::Share | Mode::Nearby | Mode::History => return,
            Mode::Receive => {
                let (Some(ticket), Some(destination)) =
                    (self.ticket.clone(), self.destination.clone())
                else {
                    return;
                };
                Request::Receive {
                    ticket,
                    destination,
                    ledger: local::Ledger::App,
                }
            }
        };
        self.generation += 1;
        let generation = self.generation;
        self.copied = false;
        self.stage = Stage::Preparing;
        let Job { cancel, mut events } = transfer::start(
            &self.runtime,
            request,
            self.local_only,
            Duration::from_secs(LIFETIMES[self.expiry].1),
        );
        self.cancel = Some(cancel);
        cx.spawn(async move |this, cx| {
            loop {
                let state = if events.changed().await.is_ok() {
                    events.borrow_and_update().clone()
                } else {
                    Stage::Failed("Transfer worker closed unexpectedly.".into())
                };
                let busy = state.busy();
                let current = this.update(cx, |this, cx| {
                    if this.generation != generation {
                        return false;
                    }
                    if !busy {
                        this.cancel = None;
                        this.local.hide();
                    }
                    if matches!(state, Stage::Done(_)) {
                        this.ticket = None;
                    }
                    this.stage = state;
                    cx.notify();
                    true
                });
                if !busy || !matches!(current, Ok(true)) {
                    break;
                }
                // At most 30 progress redraws per second, even on a fast LAN.
                cx.background_executor()
                    .timer(Duration::from_millis(34))
                    .await;
            }
        })
        .detach();
    }

    fn action(&mut self, action: Action, cx: &mut Context<Self>) {
        if self.picking
            || (self.stage.busy()
                && !matches!(action, Action::Cancel | Action::Copy | Action::Visibility))
        {
            return;
        }
        match action {
            Action::Switch(mode) => {
                self.stage = Stage::Idle;
                self.mode = mode;
                self.local.confirm_clear = false;
                if mode == Mode::History {
                    self.load_activity(false, cx);
                }
            }
            Action::Files | Action::Folder | Action::Destination => {
                if action != Action::Destination {
                    self.mode = Mode::Share;
                }
                self.select(action, cx);
            }
            Action::Visibility => self.visibility(cx),
            Action::Search => self.search(cx),
            Action::Refresh => self.load_activity(false, cx),
            Action::ConfirmClear => self.local.confirm_clear = !self.local.confirm_clear,
            Action::ClearHistory => self.load_activity(true, cx),
            Action::Network => self.local_only = !self.local_only,
            Action::Expiry => self.expiry = (self.expiry + 1) % LIFETIMES.len(),
            Action::Start => self.start(cx),
            Action::Reset => {
                self.ticket = None;
                self.paths.clear();
                self.stage = Stage::Idle;
            }
            Action::Cancel => {
                self.generation += 1;
                self.local.hide();
                if let Some(cancel) = self.cancel.take() {
                    let _ = cancel.send(());
                }
                self.stage = Stage::Idle;
            }
            Action::Paste => {
                self.mode = Mode::Receive;
                self.ticket = cx
                    .read_from_clipboard()
                    .and_then(|item| item.text())
                    .and_then(|s| transfer::clipboard_ticket(&s));
                self.stage = if self.ticket.is_some() {
                    Stage::Idle
                } else {
                    Stage::Failed("Copy a full Teleport ticket, then paste it here.".into())
                };
            }
            Action::Copy => {
                if let Stage::Sharing { ticket, .. } = &self.stage {
                    cx.write_to_clipboard(ClipboardItem::new_string(ticket.clone()));
                    self.copied = true;
                }
            }
            Action::Reveal => {
                if let Some(path) = &self.destination {
                    cx.reveal_path(path);
                }
            }
        }
        cx.notify();
    }

    fn dropped(&mut self, paths: &ExternalPaths, _: &mut Window, cx: &mut Context<Self>) {
        if self.picking || self.stage.busy() || paths.paths().is_empty() {
            return;
        }
        self.mode = Mode::Share;
        self.paths = paths.paths().to_vec();
        self.stage = Stage::Idle;
        cx.notify();
    }

    fn key(&mut self, e: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = &e.keystroke;
        let shortcut = key.modifiers.platform || key.modifiers.control;
        let action = match (shortcut, key.key.as_str()) {
            (true, "w") => {
                window.remove_window();
                return;
            }
            (true, "h") => Action::Switch(Mode::History),
            (true, "v") => Action::Paste,
            (true, "c") => Action::Copy,
            (true, "o") if self.mode == Mode::Receive => Action::Destination,
            (true, "o") if key.modifiers.shift => Action::Folder,
            (true, "o") => Action::Files,
            (false, "escape") if self.stage.busy() => Action::Cancel,
            (false, "escape") if self.local.confirm_clear => Action::ConfirmClear,
            (false, "escape") if matches!(self.mode, Mode::History | Mode::Nearby) => {
                Action::Switch(Mode::Share)
            }
            (false, "escape") => Action::Reset,
            (false, "enter") if matches!(self.stage, Stage::Done(_)) => Action::Reset,
            (false, "enter") => Action::Start,
            _ => return,
        };
        self.action(action, cx);
    }
}

fn main() {
    let runtime = Builder::new_multi_thread()
        .worker_threads(4)
        .max_blocking_threads(12)
        .enable_all()
        .build()
        .expect("cannot start the transfer runtime");
    let handle = runtime.handle().clone();
    Application::new().run(move |cx: &mut App| {
        cx.on_window_closed(|cx| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
        let bounds = Bounds::centered(None, size(px(610.), px(524.)), cx);
        cx.open_window(
            WindowOptions {
                titlebar: Some(TitlebarOptions {
                    title: Some("Teleport".into()),
                    ..Default::default()
                }),
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_min_size: Some(size(px(520.), px(480.))),
                app_id: Some("dev.teleport.desktop".into()),
                ..Default::default()
            },
            |window, cx| cx.new(|cx| Desktop::new(handle, window, cx)),
        )
        .expect("cannot open Teleport window");
        cx.activate(true);
    });
    runtime.shutdown_timeout(Duration::from_secs(2));
}
