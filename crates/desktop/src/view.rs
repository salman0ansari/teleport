use super::{Action, Desktop, LIFETIMES, Mode, Stage, transfer::bytes};
use crate::local::{Activity, Nearby, Presence, age};
use gpui::{
    Context, Div, ExternalPaths, FontWeight, Window, WindowAppearance, div, prelude::*, px,
    relative, rgb,
};

#[derive(Clone, Copy)]
struct Theme {
    canvas: u32,
    panel: u32,
    ink: u32,
    muted: u32,
    line: u32,
    action: u32,
    button_text: u32,
    tint: u32,
    danger: u32,
    good: u32,
}

impl Theme {
    fn from_window(window: &Window) -> Self {
        if matches!(
            window.appearance(),
            WindowAppearance::Dark | WindowAppearance::VibrantDark
        ) {
            Self {
                canvas: 0x17171c,
                panel: 0x202027,
                ink: 0xf5f5fe,
                muted: 0xb1b2c3,
                line: 0x393943,
                action: 0xbdb4ff,
                button_text: 0x232036,
                tint: 0x302d49,
                danger: 0xffa5aa,
                good: 0x7adfc4,
            }
        } else {
            Self {
                canvas: 0xffffff,
                panel: 0xf8f9fc,
                ink: 0x222236,
                muted: 0x636779,
                line: 0xe0e2ea,
                action: 0x5143b9,
                button_text: 0xffffff,
                tint: 0xeeebff,
                danger: 0xb42d4b,
                good: 0x0d785c,
            }
        }
    }

    fn button(
        self,
        id: &'static str,
        label: &str,
        action: Action,
        primary: bool,
        cx: &Context<Desktop>,
    ) -> impl IntoElement {
        let (background, foreground, border) = if primary {
            (self.action, self.button_text, self.action)
        } else {
            (self.canvas, self.ink, self.line)
        };
        row()
            .id(id)
            .justify_center()
            .px_4()
            .h(px(37.))
            .rounded_lg()
            .border_1()
            .border_color(rgb(border))
            .bg(rgb(background))
            .text_color(rgb(foreground))
            .text_size(px(13.))
            .font_weight(FontWeight::SEMIBOLD)
            .cursor_pointer()
            .hover(move |s| {
                if primary {
                    s.opacity(0.87)
                } else {
                    s.bg(rgb(self.tint)).border_color(rgb(self.action))
                }
            })
            .active(|s| s.opacity(0.7))
            .on_click(cx.listener(move |this, _, _, cx| this.action(action, cx)))
            .child(label.to_owned())
    }

    fn hint(self, text: impl Into<String>) -> Div {
        div()
            .text_size(px(13.))
            .text_color(rgb(self.muted))
            .child(text.into())
    }
    fn title(self, text: &str) -> Div {
        div()
            .text_size(px(21.))
            .font_weight(FontWeight::SEMIBOLD)
            .child(text.to_owned())
    }

    // Small stepped arrow drawn in native layout primitives. Direction is
    // reversed for incoming transfers; no icon font or network assets needed.
    fn arrow(self, receive: bool) -> Div {
        let mut icon = column()
            .items_center()
            .w(px(48.))
            .h(px(48.))
            .justify_center()
            .rounded_xl()
            .bg(rgb(self.tint));
        let rows = [1, 3, 5, 7, 1, 1, 1];
        for i in 0..rows.len() {
            let count = rows[if receive { 6 - i } else { i }];
            icon = icon.child(
                div()
                    .w(px(4. * count as f32))
                    .h(px(4.))
                    .bg(rgb(self.action)),
            );
        }
        icon
    }
}

fn row() -> Div {
    div().flex().items_center()
}
fn column() -> Div {
    div().flex().flex_col()
}
fn center() -> Div {
    column()
        .size_full()
        .items_center()
        .justify_center()
        .gap_3()
        .text_center()
}

impl Desktop {
    fn header(&self, t: Theme, cx: &Context<Self>) -> Div {
        let mut tabs = row()
            .gap_1()
            .p_1()
            .rounded_lg()
            .bg(rgb(t.panel))
            .border_1()
            .border_color(rgb(t.line));
        for (mode, id, name) in [
            (Mode::Share, "share-tab", "Share"),
            (Mode::Receive, "receive-tab", "Receive"),
            (Mode::Nearby, "nearby-tab", "Nearby"),
            (Mode::History, "history-tab", "History"),
        ] {
            let selected = self.mode == mode;
            tabs = tabs.child(
                row()
                    .id(id)
                    .h(px(30.))
                    .px_3()
                    .rounded_md()
                    .text_size(px(13.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(t.muted))
                    .when(selected, |s| {
                        s.bg(rgb(t.canvas)).text_color(rgb(t.ink)).shadow_sm()
                    })
                    .when(!selected && !self.stage.busy(), |s| {
                        s.cursor_pointer()
                            .hover(move |s| s.text_color(rgb(t.action)))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.action(Action::Switch(mode), cx)
                            }))
                    })
                    .child(name),
            );
        }
        row()
            .w_full()
            .justify_between()
            .child(
                row()
                    .gap_2()
                    .child(
                        row()
                            .gap(px(3.))
                            .child(div().w(px(5.)).h(px(14.)).bg(rgb(t.action)))
                            .child(div().w(px(5.)).h(px(22.)).bg(rgb(t.action)))
                            .child(div().w(px(5.)).h(px(14.)).bg(rgb(0x508bdd))),
                    )
                    .child(
                        div()
                            .text_size(px(20.))
                            .font_weight(FontWeight::BOLD)
                            .child("Teleport"),
                    ),
            )
            .child(tabs)
    }

    fn share_form(&self, t: Theme, cx: &Context<Self>) -> Div {
        let buttons = row()
            .gap_2()
            .mt_2()
            .child(t.button("files", "Choose files", Action::Files, true, cx))
            .child(t.button("folder", "Choose folder", Action::Folder, false, cx));
        let body = if self.paths.is_empty() {
            center()
                .child(t.arrow(false))
                .child(t.title("Drop files or folders here"))
                .child(t.hint("Choose what to share, then create a private ticket."))
                .child(buttons)
        } else {
            let items = self.paths.iter().map(|p| {
                div()
                    .py_1()
                    .truncate()
                    .child(p.to_string_lossy().into_owned())
            });
            column()
                .size_full()
                .p_5()
                .gap_3()
                .child(
                    row()
                        .w_full()
                        .justify_between()
                        .child(t.title(&format!("{} selected", self.paths.len())))
                        .child(t.button("clear", "Clear", Action::Reset, false, cx)),
                )
                .child(
                    column()
                        .id("files-list")
                        .flex_1()
                        .min_h(px(0.))
                        .overflow_y_scroll()
                        .text_size(px(13.))
                        .children(items),
                )
                .child(
                    row()
                        .justify_between()
                        .child(t.hint("Drop again to replace"))
                        .child(t.button("create", "Create ticket", Action::Start, true, cx)),
                )
        };
        column()
            .size_full()
            .rounded_xl()
            .bg(rgb(t.panel))
            .border_1()
            .border_dashed()
            .border_color(rgb(t.line))
            .drag_over::<ExternalPaths>(move |s, _, _, _| {
                s.bg(rgb(t.tint)).border_color(rgb(t.action))
            })
            .on_drop(cx.listener(Self::dropped))
            .child(body)
    }

    fn receive_form(&self, t: Theme, cx: &Context<Self>) -> Div {
        let ticket = self.ticket.is_some();
        let folder = self.destination.as_ref();
        let ready = ticket && folder.is_some();
        let label = if ticket {
            "Ticket added"
        } else {
            "Paste a transfer ticket"
        };
        let description = if ticket {
            "Kept hidden on this screen"
        } else {
            "Copy it from the sender first"
        };
        let form = column()
            .w_full()
            .gap_4()
            .child(
                row()
                    .justify_between()
                    .gap_2()
                    .child(
                        column()
                            .gap_1()
                            .child(div().font_weight(FontWeight::SEMIBOLD).child(label))
                            .child(t.hint(description)),
                    )
                    .child(t.button(
                        "paste",
                        if ticket { "Replace" } else { "Paste ticket" },
                        Action::Paste,
                        !ticket,
                        cx,
                    )),
            )
            .child(div().w_full().h(px(1.)).bg(rgb(t.line)))
            .child(
                row()
                    .justify_between()
                    .gap_2()
                    .child(
                        column()
                            .min_w(px(0.))
                            .flex_1()
                            .gap_1()
                            .child(div().font_weight(FontWeight::SEMIBOLD).child("Save to"))
                            .child(
                                t.hint(
                                    folder
                                        .map(|p| p.to_string_lossy().into_owned())
                                        .unwrap_or_else(|| "Choose a destination folder".into()),
                                )
                                .truncate(),
                            ),
                    )
                    .child(t.button(
                        "destination",
                        if folder.is_some() { "Change" } else { "Browse" },
                        Action::Destination,
                        ticket && folder.is_none(),
                        cx,
                    )),
            );
        column()
            .size_full()
            .justify_between()
            .bg(rgb(t.panel))
            .p_5()
            .rounded_xl()
            .border_1()
            .border_color(rgb(t.line))
            .child(form)
            .child(
                row()
                    .justify_between()
                    .gap_2()
                    .child(t.hint("Existing files stay untouched."))
                    .when(ready, |s| {
                        s.child(t.button("receive", "Receive files", Action::Start, true, cx))
                    }),
            )
    }

    fn history(&self, t: Theme, cx: &Context<Self>) -> Div {
        let rows = match &self.local.activity {
            Activity::Idle | Activity::Loading => {
                return center().child(t.hint("Reading local history…"));
            }
            Activity::Unavailable => {
                return center()
                    .child(t.title("History unavailable"))
                    .child(t.hint("Check permissions on the local state directory."))
                    .child(t.button("retry", "Try again", Action::Refresh, false, cx));
            }
            Activity::Rows(items) => items,
        };
        if rows.is_empty() {
            return center()
                .child(t.title("No transfers yet"))
                .child(t.hint("Completed downloads appear here, without names or tickets."))
                .child(t.button("refresh", "Refresh", Action::Refresh, false, cx));
        }
        if self.local.confirm_clear {
            return center()
                .child(t.title("Clear all local history?"))
                .child(t.hint("This includes command-line history. Your files stay intact."))
                .child(
                    row()
                        .gap_2()
                        .child(t.button("keep", "Keep history", Action::ConfirmClear, false, cx))
                        .child(t.button(
                            "confirm",
                            "Clear history",
                            Action::ClearHistory,
                            true,
                            cx,
                        )),
                );
        }
        let items = rows.iter().map(|record| {
            let label = match record.direction {
                teleport_state::Direction::Sent => "Sent",
                teleport_state::Direction::Received => "Received",
            };
            let count = record.files;
            let noun = if count == 1 { "file" } else { "files" };
            row()
                .w_full()
                .justify_between()
                .py_3()
                .border_b_1()
                .border_color(rgb(t.line))
                .child(
                    row()
                        .gap_3()
                        .child(div().font_weight(FontWeight::SEMIBOLD).child(label))
                        .child(t.hint(format!("{count} {noun} · {}", bytes(record.bytes)))),
                )
                .child(t.hint(age(record.timestamp)))
        });
        column()
            .size_full()
            .gap_3()
            .child(
                row()
                    .justify_between()
                    .child(t.title("Local history"))
                    .child(
                        row()
                            .gap_2()
                            .child(t.button("refresh", "Refresh", Action::Refresh, false, cx))
                            .child(t.button(
                                "clear-history",
                                "Clear all",
                                Action::ConfirmClear,
                                false,
                                cx,
                            )),
                    ),
            )
            .child(
                column()
                    .id("history-list")
                    .flex_1()
                    .min_h(px(0.))
                    .overflow_y_scroll()
                    .children(items),
            )
    }

    fn nearby(&self, t: Theme, cx: &Context<Self>) -> Div {
        let prompt = |title: &str, hint: &str, button: &str| {
            center()
                .child(t.title(title))
                .child(t.hint(hint))
                .child(t.button("search", button, Action::Search, true, cx))
        };
        match &self.local.nearby {
            Nearby::Idle => prompt(
                "Find nearby senders",
                "Search this network for senders who chose to be visible.",
                "Search for 3 seconds",
            ),
            Nearby::Searching => center()
                .child(t.title("Searching nearby…"))
                .child(t.hint("Looking for local announcements.")),
            Nearby::Unavailable => prompt(
                "Discovery unavailable",
                "No local multicast connection. You can still paste a ticket.",
                "Try again",
            ),
            Nearby::Found(list) if list.is_empty() => prompt(
                "No announcements found",
                "Ask the sender to choose Show nearby on an active share.",
                "Search again",
            ),
            Nearby::Found(list) => {
                let labels = list.iter().map(|alias| {
                    row()
                        .py_3()
                        .border_b_1()
                        .border_color(rgb(t.line))
                        .child(alias.clone())
                });
                column()
                    .size_full()
                    .gap_2()
                    .child(
                        row()
                            .justify_between()
                            .child(t.title("Nearby senders"))
                            .child(t.button("search", "Search again", Action::Search, false, cx)),
                    )
                    .child(t.hint("Labels are temporary. Verify the sender separately."))
                    .child(
                        column()
                            .id("nearby-list")
                            .flex_1()
                            .min_h(px(0.))
                            .overflow_y_scroll()
                            .children(labels),
                    )
                    .child(row().justify_end().child(t.button(
                        "paste-nearby",
                        "Paste ticket",
                        Action::Paste,
                        true,
                        cx,
                    )))
            }
        }
    }

    fn presence(&self, t: Theme, cx: &Context<Self>) -> Div {
        let (message, button) = match &self.local.presence {
            Presence::Hidden => (
                "Advertise an anonymous label on this LAN?".to_owned(),
                "Show nearby",
            ),
            Presence::Starting => ("Starting local announcement…".to_owned(), "Cancel"),
            Presence::Visible(alias) => (format!("Visible as {alias}"), "Hide"),
            Presence::Unavailable => ("Local announcements unavailable.".to_owned(), "Retry"),
            Presence::Stopping => return row().child(t.hint("Stopping local announcement…")),
        };
        row().gap_3().mt_2().child(t.hint(message)).child(t.button(
            "visibility",
            button,
            Action::Visibility,
            false,
            cx,
        ))
    }

    fn content(&self, t: Theme, cx: &Context<Self>) -> Div {
        if self.mode == Mode::History {
            return self.history(t, cx);
        }
        if self.mode == Mode::Nearby {
            return self.nearby(t, cx);
        }
        let receiving = self.mode == Mode::Receive;
        match &self.stage {
            Stage::Idle | Stage::Failed(_) => {
                if receiving {
                    self.receive_form(t, cx)
                } else {
                    self.share_form(t, cx)
                }
            }
            Stage::Preparing => center()
                .child(t.arrow(receiving))
                .child(t.title(if receiving {
                    "Connecting to sender…"
                } else {
                    "Preparing files…"
                }))
                .child(t.button("cancel", "Cancel", Action::Cancel, false, cx)),
            Stage::Sharing { size, .. } => center()
                .child(
                    row()
                        .gap_2()
                        .child(div().size(px(8.)).rounded_full().bg(rgb(t.good)))
                        .child(t.title("Sharing is live")),
                )
                .child(t.hint(size.clone()))
                .child(t.hint("Keep Teleport open. Anyone with this ticket can receive."))
                .child(
                    row()
                        .gap_2()
                        .mt_2()
                        .child(t.button("stop", "Stop sharing", Action::Cancel, false, cx))
                        .child(t.button(
                            "copy",
                            if self.copied {
                                "Copied!"
                            } else {
                                "Copy ticket"
                            },
                            Action::Copy,
                            true,
                            cx,
                        )),
                )
                .child(self.presence(t, cx)),
            Stage::Receiving {
                completed,
                total,
                reused,
            } => {
                let ratio = if *total == 0 {
                    0.
                } else {
                    (*completed as f32 / *total as f32).min(1.)
                };
                center()
                    .px_6()
                    .child(t.title(if total == completed {
                        "Verifying files…"
                    } else {
                        "Receiving files"
                    }))
                    .child(
                        row()
                            .w_full()
                            .justify_between()
                            .child(t.hint(format!("{} of {}", bytes(*completed), bytes(*total))))
                            .child(format!("{:.0}%", ratio * 100.)),
                    )
                    .child(
                        div()
                            .w_full()
                            .rounded_full()
                            .h(px(7.))
                            .bg(rgb(t.line))
                            .child(
                                div()
                                    .rounded_full()
                                    .h_full()
                                    .w(relative(ratio))
                                    .bg(rgb(t.action)),
                            ),
                    )
                    .when(*reused > 0, |s| {
                        s.child(t.hint(format!("{} reused", bytes(*reused))))
                    })
                    .child(t.button("cancel", "Cancel", Action::Cancel, false, cx))
            }
            Stage::Done(size) => center()
                .child(t.arrow(receiving))
                .child(t.title(if receiving {
                    "Files received"
                } else {
                    "Sharing ended"
                }))
                .child(t.hint(size.clone()))
                .child(
                    row()
                        .gap_2()
                        .when(receiving, |s| {
                            s.child(t.button("reveal", "Show folder", Action::Reveal, false, cx))
                        })
                        .child(t.button("done", "Done", Action::Reset, true, cx)),
                ),
        }
    }
}

impl Render for Desktop {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = Theme::from_window(window);
        let editable = !self.stage.busy() && !self.picking;
        let footer = row()
            .w_full()
            .justify_between()
            .child(
                row()
                    .id("network")
                    .gap_2()
                    .py_2()
                    .when(editable, |s| {
                        s.cursor_pointer()
                            .hover(move |s| s.text_color(rgb(t.action)))
                            .on_click(
                                cx.listener(|this, _, _, cx| this.action(Action::Network, cx)),
                            )
                    })
                    .child(
                        row()
                            .p(px(3.))
                            .h(px(18.))
                            .w(px(30.))
                            .rounded_full()
                            .bg(rgb(if self.local_only { t.action } else { t.muted }))
                            .when(self.local_only, |s| s.justify_end())
                            .child(div().size(px(12.)).rounded_full().bg(rgb(t.canvas))),
                    )
                    .child("Local network only"),
            )
            .when(self.mode == Mode::Share, |s| {
                s.child(
                    row()
                        .id("lifetime")
                        .gap_1()
                        .py_2()
                        .child(t.hint("Lifetime:"))
                        .child(LIFETIMES[self.expiry].0)
                        .when(editable, |s| {
                            s.child("↻")
                                .cursor_pointer()
                                .hover(move |s| s.text_color(rgb(t.action)))
                                .on_click(
                                    cx.listener(|this, _, _, cx| this.action(Action::Expiry, cx)),
                                )
                        }),
                )
            });
        column()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key))
            .size_full()
            .bg(rgb(t.canvas))
            .text_color(rgb(t.ink))
            .text_size(px(14.))
            .p_6()
            .gap_4()
            .child(self.header(t, cx))
            .child(column().flex_1().min_h(px(0.)).child(self.content(t, cx)))
            .when_some(
                if let Stage::Failed(error) = &self.stage {
                    Some(error.clone())
                } else {
                    None
                },
                |s, error| {
                    s.child(
                        div()
                            .text_color(rgb(t.danger))
                            .text_size(px(13.))
                            .child(error),
                    )
                },
            )
            .child(match self.mode {
                Mode::Nearby => {
                    t.hint("Presence is not authorization. You still need a private ticket.")
                }
                Mode::History => {
                    t.hint("Latest 100 transfers on this device. No file names, paths or tickets.")
                }
                _ => footer.text_size(px(13.)),
            })
    }
}
