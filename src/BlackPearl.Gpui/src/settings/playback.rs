use super::*;
use preferences::name_for;

#[derive(Clone, Default, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Rule {
    audio_language: String,
    languages: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Priority {
    Audio,
    Subtitles,
    Exception(usize),
}
fn codes(text: &str) -> Vec<String> {
    let mut result = Vec::new();
    for raw in text
        .split([',', ';', '\r', '\n'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let code = if raw == "nb" { "no" } else { raw }.to_string();
        if !result.contains(&code) {
            result.push(code);
        }
    }
    result
}
fn language(code: &str) -> String {
    if code == "off" {
        "Off (disable subtitles)".into()
    } else {
        name_for(2, code)
    }
}
fn choices(target: Priority, selected: &[String]) -> Vec<(&'static str, &'static str)> {
    let mut options = Vec::new();
    if target != Priority::Audio {
        options.push(("off", "Off (disable subtitles)"));
    }
    options.extend(track_languages());
    options.retain(|(code, _)| !selected.iter().any(|c| c == code));
    options
}
fn rules_json(rules: &[Rule]) -> Result<String> {
    let mut ready: Vec<&Rule> = Vec::new();
    for rule in rules {
        if rule.audio_language.is_empty() && rule.languages.is_empty() {
            continue;
        }
        ensure!(
            !rule.audio_language.is_empty(),
            "Choose an audio language for each subtitle exception."
        );
        ensure!(
            !ready
                .iter()
                .any(|r| r.audio_language == rule.audio_language),
            "There is already a subtitle rule for '{}'. Combine its priorities into one list.",
            rule.audio_language
        );
        ready.push(rule);
    }
    Ok(serde_json::to_string(&ready)?)
}
impl Settings {
    pub(super) fn save_rules(&mut self, cx: &mut Context<Self>) -> Result<()> {
        self.save("subtitleLanguageRules", rules_json(&self.rules)?, cx)
    }
    fn priority(&self, target: Priority) -> Vec<String> {
        match target {
            Priority::Audio => codes(&self.values["audioLanguages"]),
            Priority::Subtitles => codes(&self.values["subtitleLanguages"]),
            Priority::Exception(i) => self.rules[i].languages.clone(),
        }
    }
    fn edit_priority(
        &mut self,
        target: Priority,
        cx: &mut Context<Self>,
        edit: impl FnOnce(&mut Vec<String>),
    ) -> Result<()> {
        let mut list = self.priority(target);
        edit(&mut list);
        match target {
            Priority::Audio => self.save("audioLanguages", list.join(", "), cx),
            Priority::Subtitles => self.save("subtitleLanguages", list.join(", "), cx),
            Priority::Exception(i) => {
                self.rules[i].languages = list;
                self.save_rules(cx)
            }
        }
    }
    fn priority_row(&self, target: Priority, cx: &Context<Self>) -> Div {
        let list = self.priority(target);
        let t = self.theme;
        let mut chips = row().flex_wrap().gap(px(8.)).flex_1().min_w(px(168.));
        if list.is_empty() {
            chips = chips.child(
                self.hint(if matches!(target, Priority::Exception(_)) {
                    "Nothing chosen yet"
                } else {
                    "Video defaults"
                })
                .text_size(px(14.))
                .mx(px(2.))
                .mt(px(2.)),
            );
        }
        for (index, code) in list.iter().enumerate() {
            let mut chip = row()
                .max_w_full()
                .h(px(32.))
                .rounded_full()
                .bg(t.elevated)
                .px(px(5.))
                .child(
                    row()
                        .size(px(22.))
                        .mr(px(8.))
                        .justify_center()
                        .rounded_full()
                        .bg(t.well)
                        .text_size(px(11.))
                        .text_color(t.accent)
                        .child((index + 1).to_string()),
                )
                .child(
                    div()
                        .truncate()
                        .max_w(px(180.))
                        .mr(px(6.))
                        .child(language(code)),
                );
            for (glyph, change) in [(0xe76b, -1), (0xe76c, 1), (0xe711, 0)] {
                if change < 0 && index == 0 || change > 0 && index + 1 == list.len() {
                    continue;
                }
                chip = chip.child(
                    self.glyph(
                        format!("{target:?}-{index}-{change}"),
                        glyph,
                        true,
                        cx,
                        move |s, _, cx| {
                            s.edit_priority(target, cx, |selected| match change {
                                -1 => selected.swap(index, index - 1),
                                1 => selected.swap(index, index + 1),
                                _ => {
                                    selected.remove(index);
                                }
                            })
                        },
                    )
                    .size(px(22.)),
                );
            }
            chips = chips.child(chip);
        }
        chips = chips.child(self.picker_button(
            format!("add-{target:?}"),
            160.,
            None,
            true,
            None,
            cx,
            move |s| {
                choices(target, &s.priority(target))
                    .iter()
                    .map(|p| p.1.to_owned())
                    .collect()
            },
            move |s, i, cx| {
                let code = choices(target, &s.priority(target))[i].0;
                s.edit_priority(target, cx, |list| list.push(code.to_owned()))
            },
        ));
        let (label, width) = match target {
            Priority::Audio => ("Audio", 100.),
            Priority::Subtitles => ("Subtitles", 100.),
            Priority::Exception(_) => ("Show subtitles in", 140.),
        };
        row()
            .flex_wrap()
            .pb(px(8.))
            .when(target == Priority::Audio, |d| d.mb(px(8.)))
            .child(label_text(label).w(px(width)))
            .child(chips)
    }
    fn languages(&mut self, cx: &Context<Self>) -> Div {
        let t = self.theme;
        let reveal = std::mem::take(&mut self.reveal_new_rule);
        let mut panel=self.card().child(title("Languages"))
            .child(self.hint("BlackPearl picks the first language each video has, in this order.").mb(px(16.)))
            .child(self.priority_row(Priority::Audio,cx)).child(self.priority_row(Priority::Subtitles,cx))
            .child(col().mt(px(12.)).border_t_1().border_color(t.line).pt(px(16.))
                .child(label_text("Subtitle exceptions"))
                .child(self.hint("Override the subtitle list for specific audio languages — for example, when the audio is English, show no subtitles.").mt(px(2.)).mb(px(12.))));
        for (i, rule) in self.rules.iter().enumerate() {
            let audio = if rule.audio_language.is_empty() {
                String::new()
            } else {
                language(&rule.audio_language)
            };
            let last = i + 1 == self.rules.len();
            panel = panel.child(
                col()
                    .bg(t.well)
                    .rounded(px(14.))
                    .px(px(14.))
                    .pt(px(10.))
                    .mb(px(8.))
                    .child(
                        row()
                            .flex_wrap()
                            .mb(px(8.))
                            .child(self.hint("When the audio is").w(px(140.)))
                            .child(self.picker_button(
                                ("rule", i),
                                200.,
                                Some(audio.into()),
                                true,
                                last.then_some(&self.last_rule_audio),
                                cx,
                                |_| track_languages().map(|p| p.1.to_owned()).collect(),
                                move |s, choice, cx| {
                                    s.rules[i].audio_language =
                                        track_languages().nth(choice).unwrap().0.to_owned();
                                    s.save_rules(cx)
                                },
                            ))
                            .child(div().flex_1())
                            .child(self.glyph(
                                ("drop-rule", i),
                                0xe74d,
                                true,
                                cx,
                                move |s, _, cx| {
                                    s.rules.remove(i);
                                    s.save_rules(cx)
                                },
                            )),
                    )
                    .child(self.priority_row(Priority::Exception(i), cx))
                    .when(last && reveal, |rule| {
                        // Reveal the whole draft once, including a wrapped subtitle row.
                        let scroll = self.scroll[Section::Playback as usize].clone();
                        col()
                            .child(rule)
                            .on_children_prepainted(move |bounds, w, _| {
                                let Some(row) = bounds.first() else { return };
                                let viewport = scroll.bounds();
                                let delta = (row.bottom() - viewport.bottom())
                                    .max(px(0.))
                                    .min(row.top() - viewport.top());
                                if delta != px(0.) {
                                    scroll.set_offset(scroll.offset() - point(px(0.), delta));
                                    w.request_animation_frame();
                                }
                            })
                    }),
            );
        }
        let add = self.action("exception", true, cx, |s, window, cx| {
            s.rules.push(Rule::default());
            s.reveal_new_rule = true;
            s.last_rule_audio.focus(window, cx);
            Ok(())
        });
        panel.child(row().child(add
            .flex().items_center().h(px(40.)).gap(px(8.)).ml(px(-12.)).px(px(11.)).rounded(px(12.))
            .text_color(t.muted).hover(|d| d.bg(t.hover)).child(icon(0xe710,12.,t.muted)).child("Add exception")))
            .child(self.disclosure("how", "How language preferences work", self.explain, cx, |s| s.explain = !s.explain).mt(px(8.)))
            .when(self.explain,|d|d.child(self.hint("Each list is tried in order until the video has a matching track; an empty list uses the video's own defaults. Exceptions follow the selected audio language, and adding Off last turns subtitles off when nothing matches. Audio and subtitles you pick by hand carry on to the show's next episode until you close the app, even where these lists say otherwise; other shows and films start with these lists. Saved preferences apply to the next video; in a room, everyone follows the tracks of whoever plays the video.").mt(px(4.))))
    }
    pub(super) fn disclosure(
        &self,
        id: &'static str,
        label: &'static str,
        open: bool,
        cx: &Context<Self>,
        toggle: impl Fn(&mut Self) + 'static,
    ) -> Stateful<Div> {
        let t = self.theme;
        self.action(id, true, cx, move |s, _, _| {
            toggle(s);
            Ok(())
        })
        .flex()
        .items_center()
        .px(px(6.))
        .py(px(8.))
        .ml(px(-6.))
        .rounded(px(8.))
        .line_height(px(19.))
        .text_color(t.muted)
        .hover(move |d| d.bg(t.elevated))
        .child(
            div()
                .w(px(22.))
                .child(icon(if open { 0xe70d } else { 0xe76c }, 10., t.muted)),
        )
        .child(label)
    }
    pub(super) fn playback(&mut self, window: &Window, cx: &Context<Self>) -> Div {
        col().child(self.languages(cx)).child(self.subtitle_card(window, cx))
            .child(self.card().child(title("Streaming buffer")).child(self.hint("Playback starts as soon as a few seconds are ready. BlackPearl keeps downloading the rest of the video ahead of where you are, also while it is paused, so an uneven connection has time to catch up. During a connection interruption, playback continues for as long as buffered video lasts.")))
            .child(self.card().child(row().gap(px(14.)).flex_wrap().child(col().flex_1().min_w(px(195.))
                .child(title("Open videos with BlackPearl"))
                .child(self.hint(if cfg!(windows){"Double-click a video in File Explorer, choose Open with → BlackPearl, or drop a video on this window. To use BlackPearl for every video, choose it in Windows default apps."}else{"Choose Open With in your file manager, or set your preferred video player in your desktop's default apps."})))
                .child(self.button("default-apps","Open default apps",true,cx,|_,_,cx|default_apps(cx)))))
    }
}
fn default_apps(cx: &App) -> Result<()> {
    #[cfg(windows)]
    {
        cx.open_url("ms-settings:defaultapps");
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = cx;
        let desktop = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
        let mut command = if desktop.contains("KDE") {
            let mut c = std::process::Command::new("systemsettings");
            c.arg("kcm_componentchooser");
            c
        } else if desktop.to_lowercase().contains("xfce") {
            std::process::Command::new("xfce4-mime-settings")
        } else {
            let mut c = std::process::Command::new("gnome-control-center");
            c.arg("default-apps");
            c
        };
        if let Ok(mut child) = command.spawn() {
            std::thread::spawn(move || {
                let _ = child.wait();
            });
            return Ok(());
        }
        Err(anyhow!(
            "Couldn't open default apps. Use Open With in your file manager."
        ))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn priority_lists_keep_order_and_off() {
        assert_eq!(codes("ja; en, ja,off"), ["ja", "en", "off"]);
        assert_eq!(choices(Priority::Subtitles, &[])[0].0, "off");
        assert!(
            !choices(Priority::Audio, &["de".into()])
                .iter()
                .any(|(code, _)| matches!(*code, "de" | "off"))
        );
    }
    #[test]
    fn exception_wire_format_and_validation() {
        let rule = Rule {
            audio_language: "ja".into(),
            languages: vec!["en".into(), "off".into()],
        };
        assert_eq!(
            rules_json(&[Rule::default(), rule.clone()]).unwrap(),
            r#"[{"audioLanguage":"ja","languages":["en","off"]}]"#
        );
        assert!(rules_json(&[rule.clone(), rule]).is_err());
    }
}
