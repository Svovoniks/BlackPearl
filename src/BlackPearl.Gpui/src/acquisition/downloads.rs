//! Inline Settings > Downloads cards. Rendered inside the settings scroller.
use super::*;
use chrono::{DateTime, Local, Utc};
use view::{col, row};

fn when(at: i64) -> String {
    DateTime::from_timestamp_millis(at)
        .map(|d| d.with_timezone(&Local).format("%b %-d, %H:%M").to_string())
        .unwrap_or_default()
}

pub fn downloads(entity: &Entity<Acquisition>, cx: &App) -> impl IntoElement + use<> {
    let s = entity.read(cx);
    let t = s.theme;
    let card = |title: &'static str| {
        col()
            .w_full()
            .mt(px(16.))
            .flex_none()
            .p(px(20.))
            .gap(px(10.))
            .rounded(px(18.))
            .bg(t.surface)
            .border_1()
            .border_color(t.line)
            .child(
                div()
                    .text_size(px(17.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(title),
            )
    };
    let entry = |name: String, detail: String| {
        row().gap(px(10.)).py(px(6.)).flex_wrap().child(
            col()
                .flex_1()
                .min_w(px(155.))
                .gap(px(4.))
                .child(div().font_weight(FontWeight::SEMIBOLD).child(name))
                .child(div().text_size(px(12.5)).text_color(t.muted).child(detail)),
        )
    };
    let mut result = col()
        .w_full()
        .flex_none()
        .text_color(t.ink)
        .text_size(px(13.5));
    if let Some(issue) = &s.background_issue {
        result = result.child(div().mt(px(8.)).text_color(t.danger).child(issue.clone()));
    }
    let pending = s
        .shows
        .iter()
        .flat_map(|show| {
            show.episodes
                .iter()
                .filter(|e| e.status == "pending")
                .map(move |e| (show, e))
        })
        .collect::<Vec<_>>();
    let button =
        |id: &'static str, i: usize, label: String, action: Action, refs: Vec<EpisodeRef>| {
            let entity = entity.clone();
            let primary = action == Action::Approve;
            view::control((id, i), t, !s.acting, primary)
                .child(label)
                .on_click(move |_, _, cx| {
                    entity.update(cx, |s, cx| s.act(action, refs.clone(), cx));
                })
        };
    if !pending.is_empty() {
        let mut ready = card("Ready to download");
        if pending.len() > 1 {
            let refs: Vec<_> = pending.iter().map(|(s, e)| e.reference(s)).collect();
            ready = ready.child(
                row()
                    .gap(px(8.))
                    .child(button(
                        "download-all",
                        0,
                        format!("Download all {}", refs.len()),
                        Action::Approve,
                        refs.clone(),
                    ))
                    .child(button("skip-all", 0, "Skip all".into(), Action::Skip, refs)),
            );
        }
        for (i, (show, e)) in pending.into_iter().enumerate() {
            let mut details = e
                .releases
                .iter()
                .flatten()
                .map(|r| r.title.clone())
                .collect::<Vec<_>>();
            if e.start_at > 0 && s.settings.countdown && s.settings.enabled {
                details.push(format!("downloads at {}", when(e.start_at)))
            }
            if let Some(message) = &e.message {
                details.push(message.clone())
            }
            ready = ready.child(
                entry(format!("{} {}", show.title, e.code()), details.join(" · "))
                    .child(button(
                        "download-episode",
                        i,
                        "Download".into(),
                        Action::Approve,
                        vec![e.reference(show)],
                    ))
                    .child(button(
                        "skip-episode",
                        i,
                        "Skip".into(),
                        Action::Skip,
                        vec![e.reference(show)],
                    ))
                    .when(e.start_at > 0, |d| {
                        d.child(button(
                            "pause-episode",
                            i,
                            "Pause".into(),
                            Action::Pause,
                            vec![e.reference(show)],
                        ))
                    }),
            );
        }
        result = result.child(ready);
    }
    let mut followed = card("Followed shows")
        .when(s.checking, |d| {
            d.child(
                div()
                    .text_color(t.accent)
                    .child("Checking for new episodes…"),
            )
        })
        .when(s.shows.is_empty(), |d| {
            d.child(
                div()
                    .text_color(t.muted)
                    .child("None yet. Open a show and choose Auto-download new episodes."),
            )
        });
    let mut history = vec![];
    for (i, show) in s.shows.iter().enumerate() {
        let plugin = s
            .plugins
            .iter()
            .find(|p| p.id.eq_ignore_ascii_case(&show.plugin_id));
        let mut details = vec![
            plugin
                .map(|p| format!("With {}", p.name))
                .unwrap_or_else(|| "Plugin not installed".into()),
        ];
        let looking = show
            .episodes
            .iter()
            .filter(|e| e.status == "waiting")
            .map(|e| e.code())
            .collect::<Vec<_>>();
        if !looking.is_empty() {
            let mut summary = looking[..looking.len().min(3)].join(", ");
            if looking.len() > 3 {
                summary.push_str(&format!(" and {} more", looking.len() - 3))
            }
            details.push(format!("looking for {summary}"));
        }
        let next = show
            .listing
            .iter()
            .flatten()
            .filter_map(|e| Some((request::date(&e.air_date)?, e)))
            .filter(|(d, _)| *d > Utc::now().date_naive())
            .min_by_key(|(d, _)| *d);
        if let Some((date, e)) = next {
            details.push(format!(
                "next S{:02}E{:02} on {}",
                e.season,
                e.episode,
                date.format("%b %-d")
            ))
        } else if looking.is_empty() && show.listing.is_some() {
            details.push("no new episodes announced".into())
        }
        let (first, second) = (entity.clone(), entity.clone());
        let (change, stop) = (show.key.clone(), show.key.clone());
        followed = followed.child(
            entry(show.title.clone(), details.join(" · "))
                .child(
                    view::control(("change-source", i), t, true, false)
                        .child("Change source…")
                        .on_click(move |_, w, cx| {
                            first.update(cx, |s, cx| s.change_source(change.clone(), w, cx))
                        }),
                )
                .child(
                    view::control(("stop-following", i), t, true, false)
                        .child("Stop")
                        .on_click(move |_, w, cx| {
                            second.update(cx, |s, cx| s.open(Dialog::Stop(stop.clone()), w, cx))
                        }),
                ),
        );
        if let Some(error) = &show.problem {
            followed = followed.child(div().text_color(t.danger).child(error.clone()))
        }
        history.extend(
            show.episodes
                .iter()
                .filter(|e| !matches!(e.status.as_str(), "waiting" | "pending"))
                .map(|e| (show, e)),
        );
    }
    result = result.child(followed);
    history.sort_by_key(|(_, e)| std::cmp::Reverse(e.updated_at));
    if !history.is_empty() {
        let mut recent = card("Recent activity");
        for (i, (show, e)) in history.into_iter().take(30).enumerate() {
            let label = match e.status.as_str() {
                "downloading" => "Starting download",
                "sent" => "Sent to the plugin",
                "arrived" => "In your library",
                "skipped" => "Skipped",
                "stalled" => "Hasn't arrived yet",
                "not-found" => "No release found",
                "failed" => "Couldn't download",
                other => other,
            };
            let mut detail = format!("{label} · {}", when(e.updated_at));
            if let Some(message) = &e.message {
                detail.push_str(&format!(" · {message}"))
            }
            recent = recent.child(entry(format!("{} {}", show.title, e.code()), detail).when(
                e.retryable(),
                |d| {
                    d.child(button(
                        "retry-episode",
                        i,
                        "Retry".into(),
                        Action::Retry,
                        vec![e.reference(show)],
                    ))
                },
            ));
        }
        result = result.child(recent)
    }
    result
}
