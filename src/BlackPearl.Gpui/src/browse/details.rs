use super::*;

fn languages(codes: &[String]) -> String {
    codes
        .iter()
        .map(|code| search::language(code))
        .collect::<Vec<_>>()
        .join(", ")
}
fn extension(m: &MediaItem) -> String {
    m.path
        .rsplit_once('.')
        .map(|(_, ext)| ext.to_uppercase())
        .unwrap_or_default()
}
fn summary(m: &MediaItem) -> String {
    if m.is_music() {
        let mut parts = Vec::new();
        if let Some(a) = &m.artist {
            parts.push(format!("Artist: {a}"));
        }
        if let Some(series) = &m.series {
            parts.push(format!("Album: {series}"));
        }
        if let Some(track) = m.episode {
            let mut song = format!("Track {track}");
            if let Some(disc) = m.season.filter(|&n| n > 1) {
                song.push_str(&format!(" · Disc {disc}"));
            }
            parts.push(song);
        }
        if let Some(y) = m.year {
            parts.push(format!("Year: {y}"));
        }
        if !m.genres.is_empty() {
            parts.push(format!("Genre: {}", m.genres.join(", ")));
        }
        if let Some(s) = m.duration_seconds.filter(|&n| n > 0) {
            parts.push(format!("Length: {}", clock(s as i64)));
        }
        parts.join("\n")
    } else {
        let mut description = m
            .detail_overview()
            .unwrap_or("No overview available yet.")
            .to_string();
        if !m.genres.is_empty() {
            description.push_str(&format!("\n\nGenres: {}", m.genres.join(", ")));
        }
        if !m.cast.is_empty() {
            description.push_str(&format!("\nCast: {}", m.cast.join(", ")));
        }
        if let Some(r) = m.rating.filter(|&r| r > 0.) {
            description.push_str(&format!("\nRating: {r:.1}/10"));
        }
        if let Some(conflict) = &m.numbering_conflict {
            description.push_str(&format!("\n\n{conflict}"));
        }
        let source = if m.episode_overview.is_some() {
            &m.episode_source
        } else if m.season_overview.is_some() {
            &m.season_source
        } else {
            &m.poster_source
        };
        if let Some(s) = source {
            description.push_str(&format!("\n\nMetadata: {s}"));
        }
        description
    }
}
impl Browse {
    pub(super) fn details(&self, i: usize, cx: &mut Context<Self>) -> AnyElement {
        let t = self.theme;
        let m = &self.db.items[i];
        let film = m
            .extra_of
            .as_ref()
            .and_then(|id| self.db.by_id.get(id))
            .map(|&i| &self.db.items[i]);
        let context = m
            .series
            .clone()
            .or_else(|| film.map(|f| format!("{} · Extra", f.title)));
        let versions = self.db.versions(i);
        let mut metadata = vec![m.caption()];
        if !m.is_virtual {
            metadata.push(extension(m));
        }
        if let Some(date) = &m.air_date {
            metadata.push(date.clone());
        }
        if runtime(m) > 0 && !m.is_music() {
            metadata.push(format!("{} min", runtime(m)));
        }
        if versions.len() > 1 {
            metadata.push(version_label(&self.db.items, i, &versions));
        }
        if let (Some(w), Some(h)) = (m.file_video_width, m.file_video_height) {
            let quality = if w >= 3800 || h >= 2100 {
                "4K"
            } else if w >= 1880 || h >= 1050 {
                "1080p"
            } else if w >= 1250 || h >= 700 {
                "720p"
            } else {
                "SD"
            };
            metadata.push(quality.to_owned());
        }
        let header = col()
            .flex_1()
            .min_w_0()
            .mt(px(6.))
            .when_some(context, |s, context| {
                s.child(semibold(context, 13., t.accent).mb(px(8.)))
            })
            .child(
                serif(m.episode_display_title(), 38., t.ink)
                    .font_weight(FontWeight::SEMIBOLD)
                    .mb(px(10.)),
            )
            .child(
                text(
                    metadata
                        .into_iter()
                        .filter(|s| !s.is_empty())
                        .collect::<Vec<_>>()
                        .join(" · "),
                    14.,
                    t.muted,
                )
                .mb(px(24.)),
            );
        let mut content = header;
        if !m.is_music()
            && (m.tracks_known || !m.audio_languages.is_empty() || !m.subtitle_languages.is_empty())
        {
            let audio = if m.audio_languages.is_empty() {
                "Unknown".into()
            } else {
                languages(&m.audio_languages)
            };
            let subs = if !m.subtitle_languages.is_empty() {
                languages(&m.subtitle_languages)
            } else if m.has_subtitles {
                "Unknown".into()
            } else {
                "None".into()
            };
            content = content.child(
                col()
                    .mt(px(-12.))
                    .mb(px(22.))
                    .gap(px(4.))
                    .max_w(px(720.))
                    .children([("Audio", audio), ("Subtitles", subs)].into_iter().map(
                        |(label, value)| {
                            row()
                                .items_start()
                                .child(semibold(label, 14., t.muted).w(px(82.)))
                                .child(text(value, 14., t.muted).flex_1())
                        },
                    )),
            );
        }
        if versions.len() > 1 {
            content = content.child(
                row()
                    .flex_wrap()
                    .gap(px(8.))
                    .mt(px(-10.))
                    .mb(px(16.))
                    .children(versions.iter().copied().map(|index| {
                        let v = &self.db.items[index];
                        let id = v.id.clone();
                        let label = version_label(&self.db.items, index, &versions);
                        let key = format!("version:{}", v.title_key());
                        let value = if v.series.is_some() {
                            label.clone()
                        } else {
                            id.clone()
                        };
                        control(("version", index), t)
                            .rounded_full()
                            .h(px(34.))
                            .when(index == i, |s| s.bg(t.accent_soft).text_color(t.accent))
                            .child(div().max_w(px(270.)).truncate().child(label))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.route.location.detail = Some(id.clone());
                                cx.emit(BrowseEvent::Version(key.clone(), value.clone()));
                                this.refresh(cx);
                            }))
                    })),
            );
        }
        let playable = m.available && !m.is_virtual;
        let resume = !m.is_music() && m.position_ms >= 10_000 && !m.watched;
        let play_label = if resume {
            format!("Resume at {}", clock(m.position_ms / 1000))
        } else if m.is_music() {
            "Play".into()
        } else {
            "Play locally".into()
        };
        let commands = row()
            .gap(px(8.))
            .flex_wrap()
            .child(
                primary("play", t)
                    .px(px(20.))
                    .child(icon(0xf5b0, 14., t.accent))
                    .child(play_label)
                    .when(playable, |s| {
                        s.on_click(self.emit(BrowseEvent::Play(m.id.clone()), cx))
                    })
                    .when(!playable, |s| {
                        s.opacity(0.45).cursor(gpui::CursorStyle::Arrow)
                    }),
            )
            .when(resume, |s| {
                s.child(
                    control("restart", t)
                        .child("Start over")
                        .when(playable, |s| {
                            s.on_click(self.emit(BrowseEvent::Restart(m.id.clone()), cx))
                        })
                        .when(!playable, |s| s.opacity(0.45)),
                )
            })
            .child(
                control("together", t)
                    .child(icon(0xe716, 14., t.ink))
                    .child(if m.is_music() {
                        "Listen together"
                    } else {
                        "Watch together"
                    })
                    .when(playable, |s| {
                        s.on_click(self.emit(BrowseEvent::WatchTogether(m.id.clone()), cx))
                    })
                    .when(!playable, |s| {
                        s.opacity(0.45).cursor(gpui::CursorStyle::Arrow)
                    }),
            )
            .child(
                control("queue", t)
                    .child(icon(0xe710, 13., t.ink))
                    .child("Add to queue")
                    .when(playable, |s| {
                        s.on_click(self.emit(BrowseEvent::AddToQueue(m.id.clone()), cx))
                    })
                    .when(!playable, |s| {
                        s.opacity(0.45).cursor(gpui::CursorStyle::Arrow)
                    }),
            )
            .when(
                !m.is_music() && (!m.is_virtual || m.series.is_some()),
                |s| {
                    s.child(
                        control("watch-mark", t)
                            .child(icon(0xe73e, 13., if m.watched { t.success } else { t.ink }))
                            .child(if m.watched {
                                "Watched"
                            } else {
                                "Mark as watched"
                            })
                            .on_click(self.emit(BrowseEvent::ToggleWatched(m.id.clone()), cx)),
                    )
                },
            )
            .when(!m.available && !m.is_virtual, |s| {
                s.child(
                    control("remove", t)
                        .child("Remove from library")
                        .on_click(self.emit(BrowseEvent::Remove(vec![m.id.clone()]), cx)),
                )
            });
        let commands = commands.when(self.can_acquire(m, cx), |s| {
            s.child(
                control("acquire", t)
                    .child("Acquire")
                    .on_click(self.emit(BrowseEvent::Acquire(m.id.clone(), None), cx)),
            )
        });
        content = content.child(commands);
        if !playable {
            let notice = match file_status(m) {
                "Upcoming" => "Upcoming",
                "Missing" => "Missing",
                _ => "This file is unavailable.",
            };
            content = content.child(
                row()
                    .mt(px(8.))
                    .mb(px(12.))
                    .border_1()
                    .border_color(t.danger)
                    .rounded(px(10.))
                    .p(px(12.))
                    .child(text(notice, 14., t.danger)),
            );
        }
        content = content.child(
            text(summary(m), 15., t.muted)
                .max_w(px(720.))
                .line_height(px(24.))
                .mt(px(16.)),
        );
        let landscape = m.episode_poster.is_some() || m.generated_episode_poster.is_some();
        let dims = if landscape && self.width > 850. {
            (400., 225.)
        } else if m.is_music() {
            (230., 230.)
        } else {
            (230., 340.)
        };
        let poster = self.frame(episode_art(m), m.shown_title(), dims.0, dims.1, false);
        let mut footer = col()
            .border_t_1()
            .border_color(t.line)
            .mt(px(32.))
            .pt(px(12.))
            .mb(px(16.));
        if let Some(c) = self.db.title(&film.unwrap_or(m).id) {
            let mut clips = self.db.extras(c);
            if let Some(f) = film
                && let Some(&parent) = self.db.by_id.get(&f.id)
            {
                clips.insert(0, parent);
            }
            if !clips.is_empty() {
                footer = footer
                    .child(semibold("Extras", 14., t.muted).mb(px(10.)))
                    .child(row().flex_wrap().gap(px(8.)).mb(px(16.)).children(
                        clips.into_iter().map(|index| {
                            let other = &self.db.items[index];
                            control(("extra", index), t)
                                .child(other.shown_name().to_string())
                                .when(i == index, |s| s.bg(t.accent_soft))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.open_details(this.db.items[index].id.clone(), cx)
                                }))
                        }),
                    ));
            }
        }
        if !m.path.is_empty() && !m.is_virtual {
            footer = footer.child(self.inspector_view(m, cx));
        }
        footer = footer.child(self.matching_view(m, cx));
        div()
            .id("detail-scroll")
            .size_full()
            .overflow_y_scroll()
            .track_scroll(&self.route.page)
            .child(
                col()
                    .max_w(px(1100.))
                    .mx_auto()
                    .pr(px(8.))
                    .pb(px(24.))
                    .child(self.crumbs(cx).mb(px(24.)))
                    .child(
                        row()
                            .items_start()
                            .gap(px(32.))
                            .child(poster)
                            .child(content),
                    )
                    .child(footer),
            )
            .into_any_element()
    }
}
