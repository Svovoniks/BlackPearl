use super::*;
use crate::theme::{DISPLAY_FONT, icon};

fn row() -> Div {
    div().flex().flex_row().items_center().gap(px(8.))
}
fn column() -> Div {
    div().flex().flex_col().min_w_0()
}
fn dot(color: Hsla) -> Div {
    div().size(px(7.)).rounded_full().flex_none().bg(color)
}
fn text(value: impl Into<SharedString>, size: f32, color: Hsla) -> Div {
    div()
        .min_w_0()
        .text_size(px(size))
        .text_color(color)
        .child(value.into())
}
fn initials(value: &str) -> String {
    value
        .split_whitespace()
        .filter_map(|word| word.chars().next())
        .take(2)
        .collect::<String>()
        .to_uppercase()
}
fn time(ms: i64) -> String {
    let sec = ms.max(0) / 1000;
    if sec >= 3600 {
        format!("{}:{:02}:{:02}", sec / 3600, sec / 60 % 60, sec % 60)
    } else {
        format!("{}:{:02}", sec / 60, sec % 60)
    }
}
fn names(people: &[String]) -> String {
    match people {
        [] => String::new(),
        [a] => a.clone(),
        [a, b] => format!("{a} and {b}"),
        [a, b, c] => format!("{a}, {b} and {c}"),
        [a, b, rest @ ..] => format!("{a}, {b} and {} others", rest.len()),
    }
}
impl Rooms {
    fn button(
        &self,
        id: &'static str,
        label: &'static str,
        primary: bool,
        cx: &mut Context<Self>,
        action: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> Stateful<Div> {
        let t = self.theme;
        row()
            .id(id)
            .justify_center()
            .px(px(16.))
            .h(px(36.))
            .rounded(px(12.))
            .cursor_pointer()
            .text_size(px(13.))
            .whitespace_nowrap()
            .tab_index(0)
            .map(t.pebble(primary, true))
            .focus_visible(move |s| s.border_1().border_color(t.accent))
            .when(matches!(id, "create" | "empty-create"), |s| {
                s.child(icon(0xe710, 13., if primary { t.accent } else { t.ink }))
            })
            .child(label)
            .on_click(cx.listener(move |this, _, window, cx| action(this, window, cx)))
    }
    fn tile(&self) -> Div {
        column()
            .bg(self.theme.surface)
            .shadow(self.theme.slab())
            .rounded(px(20.))
            .border_1()
            .border_color(self.theme.line)
            .p(px(20.))
            .gap(px(12.))
    }
    fn label(&self, s: impl Into<SharedString>) -> Div {
        text(s, 13., self.theme.ink).font_weight(FontWeight::SEMIBOLD)
    }
    fn hint(&self, s: impl Into<SharedString>) -> Div {
        text(s, 12., self.theme.muted)
    }
    fn heading(&self, cx: &mut Context<Self>) -> Div {
        let t = self.theme;
        row().w_full().flex_none().flex_wrap().mb(px(20.))
            .child(text("Watch in sync with friends. Anyone in a room can play a video. Only they need the file.",13.,t.muted).flex_1().min_w(px(200.)))
            .when(self.connected() && self.state.media.is_some(),|r|r.child(self.button("return","Return to player",false,cx,|_,_,cx|cx.emit(RoomEvent::OpenPlayer))))
            .when(!self.saved.is_empty(),|r|r
                .child(self.button("join","Join a room",false,cx,|this,w,cx|this.ask(Prompt::Join,w,cx)))
                .child(self.button("create","Create room",true,cx,|this,w,cx|this.ask(Prompt::Create,w,cx))))
    }
    fn empty(&self, cx: &mut Context<Self>) -> Div {
        let t = self.theme;
        column()
            .size_full()
            .min_h(px(260.))
            .items_center()
            .justify_center()
            .child(
                row()
                    .justify_center()
                    .size(px(76.))
                    .rounded_full()
                    .bg(t.accent_soft)
                    .mb(px(22.))
                    .child(icon(0xe716, 30., t.accent)),
            )
            .child(
                text("Watch together", 26., t.ink)
                    .font_family(DISPLAY_FONT)
                    .font_weight(FontWeight::SEMIBOLD),
            )
            .child(
                text(
                    "Create a room and invite friends, or paste an invitation to join theirs.",
                    14.,
                    t.muted,
                )
                .text_center()
                .mt(px(10.))
                .mb(px(24.)),
            )
            .child(
                row()
                    .flex_wrap()
                    .justify_center()
                    .child(
                        self.button("empty-create", "Create room", true, cx, |this, w, cx| {
                            this.ask(Prompt::Create, w, cx)
                        }),
                    )
                    .child(
                        self.button("empty-join", "Join a room", false, cx, |this, w, cx| {
                            this.ask(Prompt::Join, w, cx)
                        }),
                    ),
            )
    }
    fn dialog(&self, prompt: Prompt, cx: &mut Context<Self>) -> Div {
        let (heading, action, label, help) = match prompt {
            Prompt::Create => (
                "Create room",
                "Create room",
                "Room name",
                "The room stays open for whoever has its invitation, whether or not you're in it. Anyone in the room can play a video for the others.",
            ),
            Prompt::Rename => (
                "Rename room",
                "Save name",
                "Room name",
                "The new name appears for everyone in the room.",
            ),
            Prompt::Join => (
                "Join a room",
                "Join",
                "Invitation link or room code",
                "Paste the invitation link or the 24-character code someone sent you.",
            ),
        };
        column()
            .absolute()
            .inset_0()
            .items_center()
            .justify_center()
            .bg(self.theme.canvas.opacity(0.78))
            .occlude()
            .child(
                self.tile()
                    .w_full()
                    .max_w(px(440.))
                    .shadow_lg()
                    .child(text(heading, 22., self.theme.ink).font_weight(FontWeight::SEMIBOLD))
                    .child(self.hint(help))
                    .child(self.label(label))
                    .child(div().w_full().child(self.input.clone()))
                    .when_some(self.error.clone(), |d, e| {
                        d.child(text(e, 13., self.theme.danger))
                    })
                    .child(
                        row()
                            .justify_end()
                            .child(self.button("cancel", "Cancel", false, cx, |this, _, cx| {
                                this.prompt = None;
                                this.error = None;
                                cx.notify();
                            }))
                            .child(
                                self.button("submit", action, true, cx, |this, _, cx| {
                                    this.submit(cx)
                                }),
                            ),
                    ),
            )
    }
    fn status(&self, room: &Saved) -> String {
        if self.live(room) {
            if let Some(media) = &self.state.media {
                return if self.streaming() {
                    format!("You're playing {}", media.title)
                } else {
                    let host = self
                        .roster
                        .people
                        .iter()
                        .find(|p| p.is_host)
                        .map_or("Someone", |p| &p.name);
                    format!("{host} is playing {}", media.title)
                };
            }
            return "You're in this room".into();
        }
        if let Some(p) = self.presence.get(&room.address()) {
            if p.people.is_empty() {
                "Nobody is here right now".into()
            } else {
                format!(
                    "{} {} here now",
                    names(&p.people),
                    if p.people.len() == 1 { "is" } else { "are" }
                )
            }
        } else {
            "Not connected".into()
        }
    }
    fn hero(&self, room: &Saved, cx: &mut Context<Self>) -> Div {
        let t = self.theme;
        let live = self.live(room);
        let last = self.details.get(&room.id).and_then(|d| d.last.as_ref());
        let playing = live && self.state.media.is_some();
        let title = self
            .state
            .media
            .as_ref()
            .filter(|_| live)
            .map(|m| m.title.clone())
            .or_else(|| last.map(|s| s.title.clone()))
            .unwrap_or_else(|| {
                if live {
                    "Pick something to watch together"
                } else {
                    "Nothing watched here yet"
                }
                .into()
            });
        let people: Vec<_> = self
            .roster
            .people
            .iter()
            .filter(|p| self.joined.as_ref().is_none_or(|w| w.peer != p.id))
            .map(|p| p.name.clone())
            .collect();
        let waiting: Vec<_> = self
            .state
            .people
            .iter()
            .filter(|p| p.approved && !p.ready)
            .map(|p| p.name.clone())
            .collect();
        let presence = if live {
            if playing && !waiting.is_empty() {
                format!("Waiting for {}", names(&waiting))
            } else if people.is_empty() {
                "Only you are here".into()
            } else if people.len() == 1 {
                format!("{} is here", people[0])
            } else {
                format!("Everyone's here · {}", names(&people))
            }
        } else if let Some(p) = last
            .and_then(|s| s.people.as_ref())
            .filter(|p| !p.is_empty())
        {
            format!("Last time with {}", names(p))
        } else if last.is_some() {
            "You watched alone".into()
        } else {
            "Join, then pick something from your library".into()
        };
        let can_resume = last.is_some_and(|s| s.library_id.is_some());
        let label = if playing {
            "Return to player"
        } else if can_resume {
            "Resume"
        } else if live {
            "Browse library"
        } else {
            "Join"
        };
        let target = room.clone();
        row()
            .w_full()
            .min_h(px(200.))
            .bg(t.surface)
            .border_1()
            .border_color(t.line)
            .rounded(px(20.))
            .px(px(28.))
            .py(px(18.))
            .mb(px(24.))
            .child(
                column()
                    .flex_1()
                    .gap(px(8.))
                    .child(
                        row()
                            .when(live, |r| {
                                r.child(
                                    text(if playing { "LIVE" } else { "HERE" }, 11., t.canvas)
                                        .font_weight(FontWeight::BOLD)
                                        .bg(t.success)
                                        .rounded(px(4.))
                                        .px(px(7.)),
                                )
                            })
                            .child(
                                text(room.name.clone(), 13., t.accent)
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .truncate(),
                            ),
                    )
                    .child(
                        text(title, 30., t.ink)
                            .font_family(DISPLAY_FONT)
                            .font_weight(FontWeight::SEMIBOLD)
                            .truncate(),
                    )
                    .when_some(last.filter(|s| s.position_ms > 0), |d, s| {
                        d.child(self.hint(format!("{} watched", time(s.position_ms))))
                    })
                    .child(
                        row()
                            .child(dot(if live && !people.is_empty() {
                                t.success
                            } else {
                                t.muted
                            }))
                            .child(self.hint(presence).truncate()),
                    )
                    .child(
                        row()
                            .mt(px(4.))
                            .flex_wrap()
                            .child(self.button(
                                "hero-resume",
                                label,
                                true,
                                cx,
                                move |this, _, cx| {
                                    if playing {
                                        cx.emit(RoomEvent::OpenPlayer);
                                    } else if live {
                                        this.resume_video(&target, cx);
                                    } else {
                                        this.join(target.clone(), cx);
                                        if can_resume {
                                            this.resume = Some(target.id.clone());
                                        }
                                    }
                                },
                            ))
                            .when(live, |d| {
                                d.child(self.button(
                                    "hero-leave",
                                    "Leave",
                                    false,
                                    cx,
                                    |this, _, cx| this.leave(cx),
                                ))
                            }),
                    ),
            )
            .child(
                row()
                    .size(px(112.))
                    .mr(px(30.))
                    .rounded_full()
                    .justify_center()
                    .bg(t.accent_soft)
                    .child(text(initials(&room.name), 44., t.accent).font_weight(FontWeight::BOLD)),
            )
    }
    fn info(&self, room: &Saved, cx: &mut Context<Self>) -> Div {
        let t = self.theme;
        let live = self.live(room);
        let last = self.details.get(&room.id).and_then(|d| d.last.as_ref());
        let code = room
            .code
            .as_bytes()
            .chunks(6)
            .map(String::from_utf8_lossy)
            .collect::<Vec<_>>()
            .join(" ");
        let host = url::Url::parse(&room.server)
            .ok()
            .and_then(|url| url.host_str().map(str::to_owned))
            .unwrap_or_default();
        let divider = || div().w_full().h(px(1.)).bg(t.line);
        let chosen = room.clone();
        let copy = room.code.clone();
        self.tile()
            .flex_1()
            .min_w(px(295.))
            .child(
                text(room.name.clone(), 20., t.ink)
                    .font_weight(FontWeight::SEMIBOLD)
                    .truncate(),
            )
            .child(
                row()
                    .child(dot(if live { t.success } else { t.muted }))
                    .child(self.hint(self.status(room)).truncate()),
            )
            .child(
                row()
                    .flex_wrap()
                    .child(self.button(
                        "join-saved",
                        if live { "Open player" } else { "Join" },
                        true,
                        cx,
                        move |this, _, cx| {
                            if live && this.state.media.is_none() {
                                cx.emit(RoomEvent::BrowseLibrary);
                            } else {
                                this.join(chosen.clone(), cx);
                            }
                        },
                    ))
                    .when(live, |d| {
                        d.child(
                            self.button("leave", "Leave", false, cx, |this, _, cx| this.leave(cx)),
                        )
                    })
                    .child(self.button(
                        "voice",
                        if live && self.voice_active {
                            "Leave voice"
                        } else {
                            "Join voice"
                        },
                        false,
                        cx,
                        move |this, w, cx| {
                            if !live && let Some(target) = this.saved_room().cloned() {
                                this.join(target, cx);
                                this.voice_pending = true;
                            } else {
                                this.voice(w, cx);
                            }
                        },
                    ))
                    .when(live && self.voice_active, |d| {
                        d.child(self.button(
                            "mute",
                            if self.muted { "Unmute" } else { "Mute" },
                            false,
                            cx,
                            |this, _, cx| this.toggle_mic(cx),
                        ))
                    }),
            )
            .when(
                live && self.state.media.is_some() && (self.streaming() || self.converted()),
                |d| {
                    let mut quality = row().flex_wrap();
                    let selected = self.quality();
                    if self.streaming() {
                        for id in self.quality_choices() {
                            quality = quality.child(self.button(
                                id,
                                if id == "original" { "Original" } else { id },
                                selected == id,
                                cx,
                                move |this, _, cx| this.set_quality(id, cx),
                            ));
                        }
                    } else {
                        quality = quality.child(self.label(selected));
                    }
                    let hint = if !self.streaming() {
                        "Whoever is streaming chooses the quality."
                    } else {
                        self.quality_notice
                            .as_deref()
                            .unwrap_or(if selected == "original" {
                                "The room receives the original file."
                            } else {
                                "This PC converts the video with the selected audio and subtitles."
                            })
                    };
                    d.child(divider())
                        .child(self.label("Stream quality"))
                        .child(quality)
                        .child(self.hint(hint.to_owned()))
                },
            )
            .child(divider())
            .child(self.label("Invite friends"))
            .child(text(code, 17., t.ink).font_family(if cfg!(windows) {
                "Consolas"
            } else {
                "monospace"
            }))
            .child(self.hint(format!("{host} · Anyone with the code can join")))
            .child(
                row().child(self.button("copy", "Copy code", true, cx, move |_, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()));
                    cx.emit(RoomEvent::Status("Room code copied.".into()));
                })),
            )
            .child(divider())
            .child(self.label("Last session"))
            .child(
                column()
                    .gap(px(3.))
                    .child(
                        text(
                            last.map_or_else(
                                || "Nothing watched here yet".into(),
                                |s| s.title.clone(),
                            ),
                            14.,
                            if last.is_some() { t.ink } else { t.muted },
                        )
                        .truncate(),
                    )
                    .child(self.hint(last.map_or_else(
                        || "It appears here after someone plays a video.".into(),
                        |s| {
                            if s.duration_ms > 0 && s.position_ms >= s.duration_ms - 60000 {
                                "Finished".into()
                            } else {
                                format!("Stopped at {}", time(s.position_ms))
                            }
                        },
                    ))),
            )
    }
    fn people(&self, room: &Saved, cx: &mut Context<Self>) -> Div {
        let live = self.live(room);
        let owner = live && self.joined.as_ref().is_some_and(|w| w.owner);
        let mut rows = Vec::new();
        let known = self
            .details
            .get(&room.id)
            .map_or(&[][..], |d| d.members.as_slice());
        if live {
            for p in &self.roster.people {
                let me = self.joined.as_ref().is_some_and(|w| w.peer == p.id);
                let name = if me {
                    format!("{} (you)", p.name)
                } else {
                    p.name.clone()
                };
                let mut status = if p.is_host && self.state.media.is_some() {
                    "Streaming"
                } else {
                    "Here"
                }
                .to_owned();
                let member = self
                    .state
                    .voice
                    .iter()
                    .flatten()
                    .find(|v| v.peer == p.id && v.joined);
                if let Some(v) = member {
                    status.push_str(if v.muted {
                        " · Muted"
                    } else if self.voice_speaking(v.slot) {
                        " · Speaking"
                    } else {
                        " · In voice"
                    });
                }
                if p.owner {
                    status.push_str(" · Created the room");
                }
                rows.push((
                    name,
                    status,
                    true,
                    (owner && !me).then(|| p.id.clone()),
                    false,
                    (!me && self.voice_active && member.is_some()).then(|| p.id.clone()),
                ));
            }
            for m in known.iter().filter(|m| {
                !self
                    .roster
                    .people
                    .iter()
                    .any(|p| p.guest_id.as_ref() == Some(&m.id))
            }) {
                rows.push((
                    m.name.clone(),
                    "Not here".into(),
                    false,
                    owner.then(|| m.id.clone()),
                    false,
                    None,
                ));
            }
            for m in self.roster.removed.iter().flatten() {
                rows.push((
                    m.name.clone(),
                    "Removed".into(),
                    false,
                    owner.then(|| m.id.clone()),
                    true,
                    None,
                ));
            }
        } else {
            let mut here = self
                .presence
                .get(&room.address())
                .map(|p| p.people.clone())
                .unwrap_or_default();
            for name in &here {
                rows.push((name.clone(), "Here now".into(), true, None, false, None));
            }
            for m in known {
                if let Some(index) = here.iter().position(|name| name == &m.name) {
                    here.remove(index);
                } else {
                    rows.push((m.name.clone(), "Not here".into(), false, None, false, None));
                }
            }
        }
        let count = rows.iter().filter(|r| r.2).count();
        let t = self.theme;
        self.tile()
            .flex_1()
            .min_w(px(220.))
            .child(
                row()
                    .justify_between()
                    .child(self.label("People"))
                    .when(count > 0, |d| d.child(self.hint(format!("{count} here")))),
            )
            .when(rows.is_empty(), |d| {
                d.child(
                    column()
                        .flex_1()
                        .items_center()
                        .justify_center()
                        .gap(px(12.))
                        .py(px(20.))
                        .child(
                            row()
                                .size(px(52.))
                                .rounded_full()
                                .bg(t.accent_soft)
                                .justify_center()
                                .child(icon(0xe716, 20., t.accent)),
                        )
                        .child(
                            self.hint(
                                "Nobody has joined yet. Copy the code and send it to your friends.",
                            )
                            .text_center(),
                        ),
                )
            })
            .children(rows.into_iter().enumerate().map(
                |(index, (name, status, here, target, restore, listener))| {
                    let hue = name
                        .chars()
                        .fold(0u32, |a, c| a.wrapping_mul(31).wrapping_add(c as u32))
                        % 360;
                    row()
                        .child(
                            row()
                                .size(px(32.))
                                .flex_none()
                                .rounded_full()
                                .justify_center()
                                .bg(hsla(
                                    hue as f32 / 360.,
                                    0.65,
                                    0.74,
                                    if here { 1. } else { 0.45 },
                                ))
                                .child(text(
                                    initials(&name).chars().take(1).collect::<String>(),
                                    14.,
                                    rgb(0x202020).into(),
                                )),
                        )
                        .child(
                            column()
                                .flex_1()
                                .child(self.label(name).truncate())
                                .child(self.hint(status).truncate())
                                .when_some(listener, |d, id| {
                                    let volume = self.voice_level(&id);
                                    let muted = self.voice_locally_muted(&id);
                                    let change = |up: bool| {
                                        let id = id.clone();
                                        let level = if up {
                                            volume.saturating_add(10).min(200)
                                        } else {
                                            volume.saturating_sub(10)
                                        };
                                        text(if up { "+" } else { "−" }, 16., t.accent)
                                            .id((
                                                if up { "volume-up" } else { "volume-down" },
                                                index,
                                            ))
                                            .px(px(6.))
                                            .cursor_pointer()
                                            .hover(|s| s.bg(t.accent_soft))
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.voice_set_level(&id, level, cx)
                                            }))
                                    };
                                    d.child(
                                        row()
                                            .flex_wrap()
                                            .child(change(false))
                                            .child(self.hint(format!("{volume}%")))
                                            .child(change(true))
                                            .child(
                                                text(
                                                    if muted {
                                                        "Unmute for me"
                                                    } else {
                                                        "Mute for me"
                                                    },
                                                    12.,
                                                    t.accent,
                                                )
                                                .id(("local-mute", index))
                                                .cursor_pointer()
                                                .hover(|s| s.underline())
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    this.voice_local_mute(&id, cx)
                                                })),
                                            ),
                                    )
                                }),
                        )
                        .when_some(target, |d, target| {
                            d.child(
                                text(
                                    if restore { "Let back in" } else { "Remove" },
                                    12.,
                                    if restore { t.accent } else { t.danger },
                                )
                                .id(("manage", index))
                                .cursor_pointer()
                                .hover(|s| s.underline())
                                .on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        this.send(
                                            Command::Send(
                                                Wire::new(if restore {
                                                    "restore"
                                                } else {
                                                    "remove"
                                                })
                                                .to(&target),
                                            ),
                                            cx,
                                        )
                                    },
                                )),
                            )
                        })
                },
            ))
    }
    fn catalog_view(&self, peer: &str, cx: &mut Context<Self>) -> Div {
        let t = self.theme;
        let name = self
            .roster
            .people
            .iter()
            .find(|p| p.id == peer)
            .map_or("Shared library".into(), |p| format!("{}’s library", p.name));
        let peer = peer.to_owned();
        column()
            .absolute()
            .inset_0()
            .items_center()
            .justify_center()
            .bg(t.canvas.opacity(0.9))
            .occlude()
            .child(
                self.tile()
                    .w_full()
                    .max_w(px(740.))
                    .max_h_full()
                    .child(
                        row()
                            .justify_between()
                            .child(text(name, 20., t.ink).truncate())
                            .child(
                                self.button("end-browse", "Close", false, cx, |this, _, cx| {
                                    this.close_catalog(cx)
                                }),
                            ),
                    )
                    .child(
                        row().flex_wrap().children(
                            [
                                ("shared-home", "Home", 0, true, false),
                                ("shared-all", "All", 0, false, false),
                                ("shared-movies", "Movies", 1, false, false),
                                ("shared-shows", "Shows", 2, false, false),
                                ("shared-anime", "Anime", 3, false, false),
                                ("shared-unwatched", "Unwatched", 0, false, true),
                            ]
                            .into_iter()
                            .map(
                                |(key, label, category, home, unwatched)| {
                                    let target = peer.clone();
                                    let selected = self.location.parent_id.is_none()
                                        && self.location.home == home
                                        && self.location.unwatched == unwatched
                                        && self.location.category == category;
                                    self.button(key, label, selected, cx, move |this, _, cx| {
                                        this.catalog_history.clear();
                                        let query = if home || unwatched {
                                            String::new()
                                        } else {
                                            catalog::limit(this.catalog_input.read(cx).value(), 100)
                                        };
                                        this.browse_catalog(
                                            target.clone(),
                                            catalog::Browse {
                                                category,
                                                home,
                                                unwatched,
                                                query,
                                                ..Default::default()
                                            },
                                            cx,
                                        )
                                    })
                                },
                            ),
                        ),
                    )
                    .child(
                        row()
                            .when(!self.catalog_history.is_empty(), |d| {
                                let target = peer.clone();
                                d.child(self.button(
                                    "shared-back",
                                    "Back",
                                    false,
                                    cx,
                                    move |this, _, cx| {
                                        if let Some(previous) = this.catalog_history.pop() {
                                            this.browse_catalog(target.clone(), previous, cx)
                                        }
                                    },
                                ))
                            })
                            .child(div().min_w_0().flex_1().child(self.catalog_input.clone()))
                            .when(!self.location.query.is_empty(), |d| {
                                d.child(self.button(
                                    "shared-clear",
                                    "Clear",
                                    false,
                                    cx,
                                    |this, _, cx| {
                                        this.catalog_input
                                            .update(cx, |input, cx| input.set_value("", cx));
                                        this.search_catalog(cx);
                                    },
                                ))
                            }),
                    )
                    .when_some(self.page.as_ref(), |d, page| {
                        d.child(self.label(page.location.clone()).truncate())
                    })
                    .when(self.page.is_none(), |d| {
                        d.child(self.hint("Loading library…"))
                    })
                    .when_some(self.page.as_ref(), |d, page| {
                        let before = self.location.clone();
                        let after = self.location.clone();
                        let left = peer.clone();
                        let right = peer.clone();
                        d.child(
                            column()
                                .id("guest-titles")
                                .min_h_0()
                                .overflow_y_scroll()
                                .when(page.entries.is_empty(), |d| {
                                    d.child(self.hint(
                                        "No matching titles. Try another search or category.",
                                    ))
                                })
                                .children(page.entries.iter().enumerate().map(|(i, entry)| {
                                    let peer = peer.clone();
                                    let item = entry.clone();
                                    let folder =
                                        matches!(entry.level.as_str(), "series" | "season");
                                    row()
                                        .id(("guest-item", i))
                                        .flex_none()
                                        .justify_between()
                                        .rounded(px(9.))
                                        .p(px(8.))
                                        .cursor_pointer()
                                        .hover(move |d| d.bg(t.hover))
                                        .child(
                                            div()
                                                .w(px(40.))
                                                .h(px(56.))
                                                .flex_none()
                                                .rounded(px(5.))
                                                .overflow_hidden()
                                                .bg(t.hover)
                                                .when_some(entry.image.clone(), |d, image| {
                                                    d.child(
                                                        img(image)
                                                            .size_full()
                                                            .object_fit(ObjectFit::Cover),
                                                    )
                                                }),
                                        )
                                        .child(
                                            column()
                                                .flex_1()
                                                .when_some(
                                                    entry.home_section.as_deref(),
                                                    |d, section| {
                                                        d.child(text(
                                                            match section {
                                                                "suggestions" => "Suggestions",
                                                                "continue" => "Continue watching",
                                                                "mystery" => "Random pick",
                                                                _ => "Unwatched",
                                                            },
                                                            11.,
                                                            t.accent,
                                                        ))
                                                    },
                                                )
                                                .child(self.label(entry.title.clone()).truncate())
                                                .child(self.hint(entry.caption.clone()).truncate()),
                                        )
                                        .child(text(
                                            if folder {
                                                "Open"
                                            } else if entry.position_ms > 0 {
                                                "Resume"
                                            } else {
                                                "Play"
                                            },
                                            13.,
                                            t.accent,
                                        ))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            if folder {
                                                this.catalog_history.push(this.location.clone());
                                                this.browse_catalog(
                                                    peer.clone(),
                                                    catalog::Browse {
                                                        parent_id: Some(item.id.clone()),
                                                        season: item.season,
                                                        ..Default::default()
                                                    },
                                                    cx,
                                                );
                                            } else {
                                                this.request += 1;
                                                let mut message = Wire::new("catalog-watch")
                                                    .number(this.request)
                                                    .to(&item.id);
                                                if item.position_ms > 0 {
                                                    message = message.with_text("resume");
                                                }
                                                this.send(
                                                    Command::Catalog(peer.clone(), message),
                                                    cx,
                                                );
                                            }
                                        }))
                                })),
                        )
                        .child(
                            row()
                                .flex_wrap()
                                .justify_between()
                                .when(before.parent_id.is_some(), |d| {
                                    let target = peer.clone();
                                    d.child(self.button(
                                        "all-titles",
                                        "All titles",
                                        false,
                                        cx,
                                        move |this, _, cx| {
                                            this.catalog_history.clear();
                                            this.browse_catalog(
                                                target.clone(),
                                                Default::default(),
                                                cx,
                                            )
                                        },
                                    ))
                                })
                                .when(page.page > 0, |d| {
                                    d.child(self.button(
                                        "prior-page",
                                        "Previous",
                                        false,
                                        cx,
                                        move |this, _, cx| {
                                            this.browse_catalog(
                                                left.clone(),
                                                catalog::Browse {
                                                    page: before.page.saturating_sub(1),
                                                    ..before.clone()
                                                },
                                                cx,
                                            );
                                        },
                                    ))
                                })
                                .child(self.hint(format!("{} titles", page.total)))
                                .when((page.page + 1) * 8 < page.total, |d| {
                                    d.child(self.button(
                                        "next-page",
                                        "Next",
                                        false,
                                        cx,
                                        move |this, _, cx| {
                                            this.browse_catalog(
                                                right.clone(),
                                                catalog::Browse {
                                                    page: after.page + 1,
                                                    ..after.clone()
                                                },
                                                cx,
                                            );
                                        },
                                    ))
                                }),
                        )
                    }),
            )
    }
    fn actions(&self, room: &Saved, cx: &mut Context<Self>) -> Div {
        let t = self.theme;
        let enabled = self.details.get(&room.id).is_none_or(|s| s.controls);
        let share = self.details.get(&room.id).is_some_and(|d| d.share);
        let target = room.clone();
        let choice = room.clone();
        column()
            .flex_1()
            .min_w(px(210.))
            .gap(px(12.))
            .child(
                self.tile()
                    .child(self.label("While you play a video, others can"))
                    .child(
                        row()
                            .id("play-permission")
                            .cursor_pointer()
                            .child(
                                row()
                                    .h(px(21.))
                                    .w(px(38.))
                                    .px(px(3.))
                                    .rounded_full()
                                    .bg(if enabled { t.accent } else { t.elevated })
                                    .when(enabled, |d| d.justify_end())
                                    .child(div().rounded_full().size(px(15.)).bg(if enabled {
                                        t.accent_ink
                                    } else {
                                        t.muted
                                    })),
                            )
                            .child(text("Play, pause and seek", 13., t.ink))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.set_controls(&target, !enabled, cx)
                            })),
                    )
                    .child(self.label("At any time, others can"))
                    .child(
                        row()
                            .id("browse-permission")
                            .cursor_pointer()
                            .child(
                                row()
                                    .h(px(21.))
                                    .w(px(38.))
                                    .px(px(3.))
                                    .rounded_full()
                                    .bg(if share { t.accent } else { t.elevated })
                                    .when(share, |d| d.justify_end())
                                    .child(div().rounded_full().size(px(15.)).bg(if share {
                                        t.accent_ink
                                    } else {
                                        t.muted
                                    })),
                            )
                            .child(text("Browse my library", 13., t.ink))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.details.entry(choice.id.clone()).or_default().share = !share;
                                this.write(
                                    &choice.key("libraryBrowsing"),
                                    if share { "false" } else { "true" },
                                );
                                if this.live(&choice) {
                                    this.share_library(!share, cx);
                                }
                                cx.notify();
                            })),
                    )
                    .when_some(
                        self.browser.as_ref().filter(|_| self.live(room)),
                        |d, name| {
                            d.child(
                                row()
                                    .flex_wrap()
                                    .child(self.hint(format!("{name} is browsing your library")))
                                    .child(self.button(
                                        "end-library-session",
                                        "End session",
                                        false,
                                        cx,
                                        |this, _, cx| {
                                            this.send(Command::EndLibrarySession, cx);
                                        },
                                    )),
                            )
                        },
                    )
                    .children(
                        self.roster
                            .people
                            .iter()
                            .filter(|p| {
                                p.approved && self.live(room) && self.sharing.contains(&p.id)
                            })
                            .enumerate()
                            .map(|(index, p)| {
                                let id = p.id.clone();
                                text(format!("Browse {}’s library", p.name), 13., t.accent)
                                    .id(("peer-library", index))
                                    .cursor_pointer()
                                    .hover(|s| s.underline())
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.browse_catalog(
                                            id.clone(),
                                            catalog::Browse {
                                                home: true,
                                                ..Default::default()
                                            },
                                            cx,
                                        )
                                    }))
                            }),
                    ),
            )
            .child(
                self.tile().flex_1().child(self.label("Room")).child(
                    row()
                        .flex_wrap()
                        .when(room.host_key.is_some(), |d| {
                            d.child(self.button("rename", "Rename", false, cx, |this, w, cx| {
                                this.ask(Prompt::Rename, w, cx)
                            }))
                        })
                        .child(
                            text("Forget room", 13., t.danger)
                                .id("forget")
                                .cursor_pointer()
                                .py(px(8.))
                                .hover(|s| s.underline())
                                .on_click(cx.listener(|this, _, _, cx| {
                                    if this.saved_room().is_some_and(|r| this.live(r)) {
                                        this.leave(cx);
                                    }
                                    let room = this.saved.remove(this.selected);
                                    this.details.remove(&room.id);
                                    this.selected = 0;
                                    this.presence_task = None;
                                    this.save();
                                    cx.notify();
                                })),
                        ),
                ),
            )
    }
}
impl Render for Rooms {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.poll_presence(cx);
        let t = self.theme;
        let narrow = window.viewport_size().width < px(1060.);
        let busy = self.sender.is_some() && !self.connected();
        let content =
            if let Some(room) = self.saved_room() {
                let hero = self.live_room().unwrap_or(room);
                column()
                    .w_full()
                    .child(self.hero(hero, cx))
                    .child(row().flex_wrap().mb(px(16.)).children(
                        self.saved.iter().enumerate().map(|(i, r)| {
                            let live = self.live(r);
                            let active = i == self.selected;
                            row()
                                .id(("room", i))
                                .cursor_pointer()
                                .rounded_full()
                                .h(px(36.))
                                .max_w(px(260.))
                                .px(px(16.))
                                .bg(if active { t.accent_soft } else { t.surface })
                                .border_1()
                                .border_color(if active { t.accent } else { t.line })
                                .when(
                                    live || self
                                        .presence
                                        .get(&r.address())
                                        .is_some_and(|p| !p.people.is_empty()),
                                    |d| d.child(dot(if live { t.success } else { t.muted })),
                                )
                                .child(
                                    text(
                                        r.name.clone(),
                                        13.,
                                        if active { t.accent } else { t.ink },
                                    )
                                    .truncate(),
                                )
                                .hover(move |d| if active { d } else { d.bg(t.hover) })
                                .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                                    this.selected = i;
                                    this.error = None;
                                    if event.click_count() >= 2
                                        && let Some(room) = this.saved_room().cloned()
                                    {
                                        this.join(room, cx);
                                    }
                                    cx.notify();
                                }))
                        }),
                    ))
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .gap(px(12.))
                            .when(narrow, |d| d.flex_col())
                            .child(self.info(room, cx))
                            .child(self.people(room, cx))
                            .child(self.actions(room, cx)),
                    )
            } else {
                self.empty(cx)
            };
        column()
            .relative()
            .size_full()
            .text_color(t.ink)
            .child(self.heading(cx))
            .when(busy, |d| {
                d.child(
                    row()
                        .mb(px(16.))
                        .child(self.hint("Connecting to the room…"))
                        .child(self.button(
                            "cancel-connect",
                            "Cancel",
                            false,
                            cx,
                            |this, _, cx| this.leave(cx),
                        )),
                )
            })
            .when_some(
                self.error.clone().filter(|_| self.prompt.is_none()),
                |d, error| d.child(text(error, 13., t.danger).mb(px(12.))),
            )
            .child(
                div()
                    .id("room-scroll")
                    .min_h_0()
                    .flex_1()
                    .overflow_y_scroll()
                    .pb(px(20.))
                    .child(content),
            )
            .when_some(self.viewing.as_deref(), |d, id| {
                d.child(self.catalog_view(id, cx))
            })
            .when_some(self.prompt, |d, prompt| d.child(self.dialog(prompt, cx)))
    }
}
