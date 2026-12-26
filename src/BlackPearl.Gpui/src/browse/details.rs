use super::*;

// WPF sizes the frame to the scaled image. Its 230 × 340 box is only
// visible when there is no artwork.
fn poster_size(image: Option<(i32, i32)>, available: f32) -> (f32, f32) {
    let Some((w, h)) = image.filter(|&(w, h)| w > 0 && h > 0) else {
        return (230., 340.);
    };
    let (w, h) = (w as f32, h as f32);
    let scale = (available.clamp(230., 400.) / w).min(345. / h);
    (w * scale, h * scale)
}

fn quality_label(w: i32, h: i32) -> Option<&'static str> {
    if w <= 0 || h <= 0 {
        return None;
    }
    // Account for films encoded without the letterbox bars.
    Some(match i64::from(h).max((i64::from(w) * 9 + 15) / 16) {
        4000.. => "8K",
        2000.. => "4K",
        1300.. => "QHD",
        1000.. => "FHD",
        700.. => "HD",
        _ => "SD",
    })
}

fn quality_plate(m: &MediaItem, t: Theme) -> Option<Div> {
    if m.is_music() || m.is_virtual {
        return None;
    }
    let label = quality_label(m.file_video_width?, m.file_video_height?)?;
    let colors = match label {
        "8K" => Some([(0xdcc6ff, 0xa283e0), (0x8e6bd0, 0x6a47ae)]),
        "4K" => Some([(0xf8de80, 0xd6a73a), (0xd2a12c, 0xa47610)]),
        "QHD" => Some([(0xd8e8f7, 0x97b7d4), (0x6f94ba, 0x4c7096)]),
        "FHD" => Some([(0xf0f2f5, 0xafb7c0), (0x89929c, 0x5e6772)]),
        "HD" => Some([(0xebb78c, 0xb3774a), (0xc27f4e, 0x93562b)]),
        _ => None,
    };
    Some(
        center()
            .flex_none()
            .rounded(px(4.))
            .px(px(5.))
            .h(px(19.))
            .bg(t.muted)
            .when_some(colors, |el, stops| {
                let (top, bottom) = stops[usize::from(t.light)];
                el.bg(linear_gradient(
                    180.,
                    linear_color_stop(gpui::rgb(top), 0.),
                    linear_color_stop(gpui::rgb(bottom), 1.),
                ))
            })
            .child(text(label, 12., t.canvas).font_weight(FontWeight::BLACK)),
    )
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
    pub(super) fn details(
        &self,
        i: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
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
        // DetailTitle uses Sitka Heading's natural baseline. Move the ink
        // within the line box, preserving the metadata and button positions.
        let baseline = window.pixel_snap(px(38. * 0.882));
        let title_offset = baseline - crate::theme::display_baseline(window, 38., 48.);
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
                    .line_height(px(48.))
                    .relative()
                    .top(title_offset)
                    .mb(px(10.)),
            )
            .child(
                row()
                    .flex_wrap()
                    .gap_x(px(11.))
                    .child(text(
                        metadata
                            .into_iter()
                            .filter(|s| !s.is_empty())
                            .collect::<Vec<_>>()
                            .join(" · "),
                        14.,
                        t.muted,
                    ))
                    .children(quality_plate(m, t))
                    .mb(px(25.)),
            );
        let mut content = header;
        if let Some((audio, subs)) = self.inspector.tracks.clone() {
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
                                .child(
                                    row()
                                        .flex_1()
                                        .min_w_0()
                                        .flex_wrap()
                                        .gap_x(px(8.))
                                        .child(text(value, 14., t.muted))
                                        .when(label == "Subtitles", |row| {
                                            row.child(
                                                text("Find online", 14., t.accent)
                                                    .id("detail-find-subtitles")
                                                    .tab_index(0)
                                                    .cursor_pointer()
                                                    .underline()
                                                    .focus_visible(crate::theme::keyboard_focus(
                                                        t.accent,
                                                    ))
                                                    .on_click(self.emit(
                                                        BrowseEvent::FindSubtitles(m.id.clone()),
                                                        cx,
                                                    )),
                                            )
                                        }),
                                )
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
        let resume = m.can_resume();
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
                            .on_click(self.emit(
                                if m.watched {
                                    BrowseEvent::SetWatched(
                                        self.db
                                            .marked(i, Level::File, false)
                                            .into_iter()
                                            .map(|index| self.db.items[index].id.clone())
                                            .collect(),
                                        false,
                                    )
                                } else {
                                    BrowseEvent::MarkSelectedWatched {
                                        files: vec![m.id.clone()],
                                        grouped: vec![],
                                    }
                                },
                                cx,
                            )),
                    )
                },
            )
            .when(!m.available && !m.is_virtual, |s| {
                s.child(
                    control("remove", t)
                        .child("Remove from library")
                        .on_click(self.emit(BrowseEvent::Remove(Removal::file(m.id.clone())), cx)),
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
        if m.series.is_none()
            && let Some(panel) = self.tracking_panel(m, cx)
        {
            content = content.child(panel.mt(px(12.)));
        } else if !playable {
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
                .mt(px(22.)),
        );
        let art = episode_art(m);
        let image = art.and_then(|path| {
            let resource = gpui::Resource::Path(PathBuf::from(path).into());
            let size = window
                .use_asset::<gpui::ImgResourceLoader>(&resource, cx)?
                .ok()?
                .size(0);
            Some((size.width.0, size.height.0))
        });
        let dims = poster_size(image, self.width - 300.);
        // The detail page in MainWindow.xaml layers four translucent
        // rounded borders behind the poster. A grid card's inset highlight
        // would paint a light stripe over the top row of the image.
        let poster = div()
            .relative()
            .flex_none()
            .w(px(dims.0))
            .h(px(dims.1))
            .children(
                [
                    (9., -3., 15., 0x0a),
                    (6., -1., 11., 0x0f),
                    (3., 1., 7., 0x14),
                    (1., 3., 4., 0x1a),
                ]
                .into_iter()
                .map(|(spread, top, bottom, opacity)| {
                    div()
                        .absolute()
                        .left(px(-spread))
                        .right(px(-spread))
                        .top(px(top))
                        .bottom(px(-bottom))
                        .rounded(px(12. + spread))
                        .bg(rgba(opacity))
                }),
            )
            .child(self.frame(art, m.shown_title(), dims.0, dims.1, true));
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
            // Let the left edge of the breadcrumb and expander buttons
            // extend past the artwork without clipping their hover rings.
            .h_full()
            .ml(px(-8.))
            .pl(px(8.))
            .overflow_y_scroll()
            .track_scroll(&self.route.page)
            .child(
                col()
                    .max_w(px(1100.))
                    .mx_auto()
                    .pr(px(5.))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn poster_follows_real_artwork_instead_of_the_placeholder() {
        for (source, expected) in [
            (None, (230., 340.)),
            (Some((0, 0)), (230., 340.)),
            (Some((256, 256)), (345., 345.)),
            (Some((600, 900)), (230., 345.)),
            (Some((1920, 1080)), (400., 225.)),
        ] {
            assert_eq!(poster_size(source, 900.), expected);
        }
        assert_eq!(poster_size(Some((800, 400)), 300.), (300., 150.));
    }

    #[test]
    fn plate_handles_widescreen_crops_and_failed_probes() {
        for (w, h, expected) in [
            (7680, 3200, "8K"),
            (3840, 1600, "4K"),
            (3440, 1440, "QHD"),
            (1920, 800, "FHD"),
            (1440, 1080, "FHD"),
            (1280, 536, "HD"),
            (640, 480, "SD"),
        ] {
            assert_eq!(quality_label(w, h), Some(expected));
        }
        assert!(quality_label(0, 1080).is_none());
        assert!(quality_label(1920, 0).is_none());
    }
}
