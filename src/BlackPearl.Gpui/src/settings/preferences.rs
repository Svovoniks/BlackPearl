use super::*;
use url::{Host, Url};

const PROVIDERS: [(&str, &str); 3] = [
    ("tmdb", "TMDB"),
    ("tvmaze", "TVmaze"),
    ("wikipedia", "Wikipedia"),
];
const MODES: [&str; 4] = [
    "Fill missing metadata",
    "Refresh text metadata",
    "Refresh text and replace downloaded artwork",
    "Retry missing artwork",
];

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct Metadata {
    providers: Option<Vec<String>>,
    language: String,
    country: String,
    pub refresh_days: u16,
    import_missing: bool,
    import_upcoming: bool,
    save_nfo: bool,
    display_specials_within_seasons: bool,
    combine_show_folders: bool,
    #[serde(flatten)]
    extra: HashMap<String, Value>,
}

impl Default for Metadata {
    fn default() -> Self {
        Self {
            providers: None,
            language: "en-US".into(),
            country: "US".into(),
            refresh_days: 7,
            import_missing: false,
            import_upcoming: false,
            save_nfo: false,
            display_specials_within_seasons: false,
            combine_show_folders: true,
            extra: HashMap::new(),
        }
    }
}
impl Metadata {
    fn enabled(&self, id: &str) -> bool {
        self.providers
            .as_ref()
            .is_none_or(|p| p.iter().any(|value| value == id))
    }
    pub(super) fn order(&self) -> Vec<String> {
        let mut ids = Vec::new();
        for id in self
            .providers
            .iter()
            .flatten()
            .map(String::as_str)
            .chain(PROVIDERS.iter().map(|x| x.0))
        {
            if PROVIDERS.iter().any(|p| p.0 == id) && !ids.iter().any(|x| x == id) {
                ids.push(id.to_owned());
            }
        }
        ids
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct FollowSettings {
    enabled: bool,
    countdown: bool,
    countdown_minutes: u8,
    desktop_icon: bool,
    #[serde(flatten)]
    extra: HashMap<String, Value>,
}
impl Default for FollowSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            countdown: false,
            countdown_minutes: 5,
            desktop_icon: false,
            extra: HashMap::new(),
        }
    }
}

// Same shapes as CultureInfo's language, territory and neutral culture pickers.
// English display names in locales.txt were exported from ICU 78.
pub(super) fn locales(section: usize) -> impl Iterator<Item = (&'static str, &'static str)> {
    let data = include_str!("locales.txt");
    data.split(if data.contains("\r\n") {
        "\r\n\r\n"
    } else {
        "\n\n"
    })
    .nth(section)
    .unwrap_or("")
    .lines()
    .filter_map(|line| line.split_once(' '))
}
pub(super) fn name_for(section: usize, code: &str) -> String {
    locales(section)
        .find(|(key, _)| *key == code)
        .map(|(_, name)| name)
        .unwrap_or(code)
        .to_owned()
}
pub(super) fn server_url(input: &str) -> Option<Url> {
    let url = Url::parse(input.trim()).ok()?;
    let local = match url.host() {
        Some(Host::Domain(name)) => name.eq_ignore_ascii_case("localhost"),
        Some(Host::Ipv4(ip)) => ip.is_loopback(),
        Some(Host::Ipv6(ip)) => ip.is_loopback(),
        _ => false,
    };
    ((url.scheme() == "https" || url.scheme() == "http" && local)
        && url.host().is_some()
        && url.username().is_empty()
        && url.password().is_none()
        && url.fragment().is_none()
        && url.query().is_none())
    .then_some(url)
}
impl Settings {
    pub(crate) fn display_specials_within_seasons(&self) -> bool {
        self.metadata.display_specials_within_seasons
    }

    pub(super) fn save_profile(&mut self, cx: &mut Context<Self>) -> Result<()> {
        let name = self.field("name", cx);
        ensure!(!name.trim().is_empty(), "Enter a display name.");
        ensure!(
            name.trim().chars().count() <= 40,
            "Use up to 40 characters for your display name."
        );
        let server = self.field("server", cx);
        ensure!(
            server_url(&server).is_some(),
            "Enter an HTTPS server address, or an HTTP localhost address for testing. Do not include credentials, a query or an invitation code."
        );
        self.save("name", name.trim(), cx)?;
        self.save("server", server.trim().trim_end_matches('/'), cx)
    }
    pub(super) fn profile(&self, cx: &Context<Self>) -> Div {
        let enabled = self.checked("phoneRemote");
        let mut page = col();
        for (key, label, hint) in [
            (
                "name",
                "Your display name",
                "Shown to everyone in your watch rooms.",
            ),
            (
                "server",
                "BlackPearl server",
                "Change the server only if you host your own.",
            ),
        ] {
            page = page.child(
                self.card()
                    .child(title(label).mb(px(10.)))
                    .child(self.input(key, 460.))
                    .child(self.hint(hint).mt(px(6.))),
            );
        }
        let mut main=self.card().child(title("Phone remote").mb(px(12.)))
            .child(self.hint("Control playback on this PC from BlackPearl Mobile on your phone, at home or away, or browse this library and watch it on the phone, then carry on here from the same moment."))
            .child(self.toggle("phoneRemote","Allow paired phones to control BlackPearl",true,cx).mt(px(14.)))
            .child(self.toggle("phoneRemoteCanStart","Phones can start videos and change queues on their own",enabled,cx).mt(px(10.)))
            .child(self.toggle("phoneRemoteWhileClosed","Phones can browse and watch while BlackPearl is closed",enabled,cx).mt(px(10.)))
            .child(self.toggle("phoneRemoteAtSignIn",if cfg!(windows){"Also when I sign in to Windows, before BlackPearl is opened"}else{"Also when I sign in, before BlackPearl is opened"},enabled&&self.checked("phoneRemoteWhileClosed"),cx).mt(px(8.)).ml(px(28.)))
            .child(self.hint(if self.root.as_deref().is_some_and(crate::phone::background::allowed) {
                "BlackPearl's icon stays in the notification area meanwhile. Right-click it to turn this off."
            } else {
                "Background hosting and sign-in are disabled for this launch."
            }).ml(px(28.)).mt(px(6.)))
            .child(row().mt(px(16.)).gap(px(10.)).child(self.hint(if enabled{self.phone_status.clone()}else{"Off. Phones can't connect.".to_string()}).flex_1())
                .child(self.button("pair",if self.pairing.is_some(){"Cancel pairing"}else{"Pair a phone"},enabled,cx,|s,_,cx|{
                    if s.pairing.is_some(){s.close_pairing(cx);}
                    else{s.save_profile(cx)?;cx.emit(SettingsEvent::PairPhone);}
                    Ok(())
                })));
        if let Some(qr) = &self.pairing {
            main = main.child(
                col()
                    .items_center()
                    .mt(px(14.))
                    .gap(px(8.))
                    .child(img(qr.clone()).size(px(246.)))
                    .child(self.hint("Scan this code in BlackPearl Mobile within 10 minutes.")),
            );
        }
        let mut paired = self.card().child(title("Paired phones").mb(px(12.)));
        let mut phones: Vec<Value> =
            serde_json::from_str(&self.values["phoneRemotePhones"]).unwrap_or_default();
        phones.sort_by_key(|p| std::cmp::Reverse(p["lastSeen"].as_i64().unwrap_or(0)));
        if phones.is_empty() {
            paired = paired.child(self.hint(
                "No phones yet. Choose Pair a phone and scan the code with BlackPearl Mobile.",
            ));
        }
        for (index, phone) in phones.iter().enumerate() {
            let Some(id) = phone["id"].as_str().map(str::to_owned) else {
                continue;
            };
            let when = phone["lastSeen"]
                .as_i64()
                .and_then(chrono::DateTime::from_timestamp_millis)
                .map(|date| {
                    date.with_timezone(&chrono::Local)
                        .format("Last used %b %d, %Y")
                        .to_string()
                })
                .unwrap_or_default();
            paired = paired.child(
                row()
                    .my(px(6.))
                    .child(
                        col()
                            .flex_1()
                            .child(label_text(
                                phone["name"].as_str().unwrap_or("Phone").to_owned(),
                            ))
                            .child(self.hint(when)),
                    )
                    .child(
                        self.button(("forget", index), "Remove", true, cx, move |s, _, cx| {
                            let current = s
                                .library
                                .setting("phoneRemotePhones")?
                                .unwrap_or_else(|| "[]".to_owned());
                            let mut phones: Vec<Value> = serde_json::from_str(&current)?;
                            phones.retain(|p| p["id"] != id);
                            s.save("phoneRemotePhones", serde_json::to_string(&phones)?, cx)
                        }),
                    ),
            );
        }
        page.child(main).child(paired)
    }
    fn change_metadata(
        &mut self,
        cx: &mut Context<Self>,
        edit: impl FnOnce(&mut Metadata),
    ) -> Result<()> {
        let mut next = self.metadata.clone();
        edit(&mut next);
        let locale =
            self.metadata.country != next.country || self.metadata.language != next.language;
        let episodes = self.metadata.import_missing != next.import_missing
            || self.metadata.import_upcoming != next.import_upcoming;
        // System.Text.Json also writes computed properties. Don't retain stale values.
        next.extra.remove("providerOrder");
        next.extra.remove("locale");
        self.save("metadata-options", serde_json::to_string(&next)?, cx)?;
        self.metadata = next;
        if self.checked("artwork") {
            if episodes {
                cx.emit(SettingsEvent::RefreshMetadata(4));
            }
            if locale {
                self.locale_refresh = Some(cx.spawn(async move |view, cx| {
                    cx.background_executor()
                        .timer(Duration::from_millis(1500))
                        .await;
                    let _ = view.update(cx, |s, cx| {
                        if s.checked("artwork") {
                            cx.emit(SettingsEvent::RefreshMetadata(1));
                        }
                    });
                }));
            }
        }
        Ok(())
    }
    fn change_provider(
        &mut self,
        index: usize,
        other: Option<usize>,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        let mut order = self.providers.clone();
        if let Some(to) = other {
            order.swap(index, to);
        }
        let enabled = order
            .iter()
            .enumerate()
            .filter(|(i, key)| self.metadata.enabled(key) ^ (other.is_none() && *i == index))
            .map(|(_, key)| key.clone())
            .collect();
        self.change_metadata(cx, |m| m.providers = Some(enabled))?;
        self.providers = order;
        Ok(())
    }
    pub(super) fn save_metadata_fields(&mut self, cx: &mut Context<Self>) -> Result<()> {
        if self.metadata.refresh_days != 0 {
            let days = self
                .field("days", cx)
                .trim()
                .parse::<u16>()
                .unwrap_or_default();
            ensure!(
                (1..=365).contains(&days),
                "Enter a whole number from 1 to 365, or choose Never."
            );
            if self.metadata.refresh_days != days {
                self.change_metadata(cx, |m| m.refresh_days = days)?;
            }
        }
        self.save_tmdb(cx)
    }
    fn step(&mut self, by: i32, cx: &mut Context<Self>) -> Result<()> {
        let days = self
            .field("days", cx)
            .parse::<i32>()
            .unwrap_or(7)
            .saturating_add(by)
            .clamp(1, 365);
        self.set_field("days", days.to_string(), cx);
        self.change_metadata(cx, |m| m.refresh_days = days as u16)
    }
    pub(super) fn metadata_page(&self, cx: &Context<Self>) -> Div {
        let t = self.theme;
        let m = &self.metadata;
        let mut list = col().bg(t.canvas).p(px(6.)).rounded(px(14.));
        for (index, id) in self.providers.iter().enumerate() {
            let label = PROVIDERS.iter().find(|(key, _)| key == id).unwrap().1;
            list = list.child(
                row()
                    .px(px(8.))
                    .py(px(4.))
                    .rounded(px(8.))
                    .hover(|d| d.bg(t.hover))
                    .child(
                        self.switch(
                            ("provider", index),
                            label,
                            m.enabled(id),
                            true,
                            cx,
                            move |s, _, cx| s.change_provider(index, None, cx),
                        )
                        .flex_1(),
                    )
                    .child(
                        self.glyph(("up", index), 0xe70e, index > 0, cx, move |s, _, cx| {
                            s.change_provider(index, Some(index - 1), cx)
                        }),
                    )
                    .child(self.glyph(
                        ("down", index),
                        0xe70d,
                        index + 1 < self.providers.len(),
                        cx,
                        move |s, _, cx| s.change_provider(index, Some(index + 1), cx),
                    )),
            );
        }
        let sources=self.card().child(title("Sources"))
            .child(self.toggle("artwork","Automatically fetch artwork and metadata",true,cx))
            .child(label_text("Providers · in priority order").mt(px(14.)).mb(px(6.))).child(list)
            .child(self.hint("Providers receive title searches, never video files. Disable all to use local metadata.").mt(px(8.)))
            .child(self.toggle("tmdb-relay","Reach TMDB through the room server when this network blocks it",true,cx).mt(px(14.)))
            .child(self.hint("Only the built-in server can relay searches with the app key. Personal keys go directly to TMDB. Custom HTTPS servers can relay artwork only."))
            .when_some(self.library.tmdb_relay.hint(), |card, status| card.child(self.hint(status).mt(px(6.))));
        let mut region = row().gap(px(16.)).flex_wrap().mt(px(8.));
        for (index, label, code) in [(0, "Language", &m.language), (1, "Country", &m.country)] {
            region = region.child(
                col()
                    .max_w_full()
                    .child(label_text(label).mb(px(6.)))
                    .child(self.picker(
                        label,
                        270.,
                        name_for(index, code),
                        true,
                        cx,
                        move |_| locales(index).map(|(_, n)| n.to_owned()).collect(),
                        move |s, i, cx| {
                            s.change_metadata(cx, |m| {
                                let value = locales(index).nth(i).unwrap().0.to_owned();
                                if index == 0 {
                                    m.language = value;
                                } else {
                                    m.country = value;
                                }
                            })
                        },
                    )),
            );
        }
        let refresh = m.refresh_days != 0;
        let mut settings = self
            .card()
            .child(title("Refresh and organization").mb(px(10.)))
            .child(
                row()
                    .flex_wrap()
                    .gap(px(8.))
                    .mb(px(10.))
                    .child(self.switch(
                        "never",
                        "Never refresh automatically",
                        !refresh,
                        true,
                        cx,
                        |s, never, cx| {
                            let days = if never {
                                0
                            } else {
                                s.field("days", cx)
                                    .parse::<u16>()
                                    .unwrap_or(7)
                                    .clamp(1, 365)
                            };
                            if !never {
                                s.set_field("days", days.to_string(), cx);
                            }
                            s.change_metadata(cx, |m| m.refresh_days = days)
                        },
                    ))
                    .child(self.hint("Every").ml(px(8.)))
                    .child(self.glyph("less", 0xe921, refresh, cx, |s, _, cx| s.step(-1, cx)))
                    .child(if refresh {
                        div().w(px(60.)).child(self.fields["days"].clone())
                    } else {
                        row()
                            .justify_center()
                            .w(px(60.))
                            .h(px(38.))
                            .rounded(px(10.))
                            .bg(t.well)
                            .opacity(0.45)
                            .child(self.field("days", cx))
                    })
                    .child(self.glyph("more", 0xe710, refresh, cx, |s, _, cx| s.step(1, cx)))
                    .child(self.hint("days (1–365)")),
            );
        for (i, (label, on)) in [
            (
                "Combine show folders when provider IDs match",
                m.combine_show_folders,
            ),
            ("Show missing episodes", m.import_missing),
            ("Show upcoming episodes", m.import_upcoming),
            (
                "Show specials within their aired seasons when placement is known",
                m.display_specials_within_seasons,
            ),
            ("Save metadata beside videos as NFO files", m.save_nfo),
        ]
        .into_iter()
        .enumerate()
        {
            settings = settings.child(self.switch(
                ("metadata", i),
                label,
                on,
                true,
                cx,
                move |s, v, cx| {
                    s.change_metadata(cx, |m| match i {
                        0 => m.combine_show_folders = v,
                        1 => m.import_missing = v,
                        2 => m.import_upcoming = v,
                        3 => m.display_specials_within_seasons = v,
                        _ => m.save_nfo = v,
                    })
                },
            ));
        }
        let manual = self
            .card()
            .child(title("Manual refresh"))
            .child(self.hint("Uses saved preferences."))
            .child(
                row()
                    .mt(px(12.))
                    .flex_wrap()
                    .gap(px(10.))
                    .child(self.picker(
                        "mode",
                        338.,
                        MODES[self.mode],
                        true,
                        cx,
                        |_| MODES.iter().map(|s| s.to_string()).collect(),
                        |s, i, _| {
                            s.mode = i;
                            Ok(())
                        },
                    ))
                    .child(self.button(
                        "fetch",
                        "Fetch artwork and metadata",
                        true,
                        cx,
                        |s, _, cx| {
                            s.save_metadata_fields(cx)?;
                            cx.emit(SettingsEvent::RefreshMetadata(s.mode));
                            Ok(())
                        },
                    )),
            );
        col()
            .child(sources)
            .child(self.card().child(title("Region")).child(region))
            .child(settings)
            .child(self.tmdb_card())
            .child(manual)
    }

    fn change_downloads(
        &mut self,
        cx: &mut Context<Self>,
        edit: impl FnOnce(&mut FollowSettings),
    ) -> Result<()> {
        let mut next = self.follow.clone();
        edit(&mut next);
        next.extra.remove("minutes");
        self.save("follow-settings", serde_json::to_string(&next)?, cx)?;
        self.follow = next;
        Ok(())
    }
    pub(super) fn downloads(&self, cx: &Context<Self>) -> Div {
        let f = &self.follow;
        let mut choices = row().flex_wrap().mb(px(8.));
        for (label, countdown) in [
            ("Ask me first", false),
            ("Download after a countdown", true),
        ] {
            choices = choices.child(self.word(
                label,
                label,
                f.countdown == countdown,
                false,
                f.enabled,
                cx,
                move |s, _, cx| s.change_downloads(cx, |f| f.countdown = countdown),
            ));
        }
        if f.countdown {
            choices = choices.child(self.picker(
                "minutes",
                140.,
                format!("{} minutes", f.countdown_minutes),
                f.enabled,
                cx,
                |_| [2, 5, 15].map(|n| format!("{n} minutes")).to_vec(),
                |s, i, cx| s.change_downloads(cx, |f| f.countdown_minutes = [2, 5, 15][i]),
            ));
        }
        let checked = self.values["follow-checked"]
            .parse::<i64>()
            .ok()
            .filter(|v| *v > 0)
            .and_then(chrono::DateTime::from_timestamp_millis);
        let status = if !f.enabled {
            "Off. Followed shows aren't checked.".to_string()
        } else if let Some(at) = checked {
            at.with_timezone(&chrono::Local)
                .format("Last checked %b %d, %H:%M.")
                .to_string()
        } else {
            "Not checked yet.".to_string()
        };
        let (checking, has_shows) = self
            .acquisition
            .as_ref()
            .map(|a| a.read(cx).check_state())
            .unwrap_or_default();
        let main=self.card().child(title("Auto-download new episodes").mb(px(12.)))
            .child(self.switch("follow","Check the shows I follow for new episodes every hour, even when BlackPearl is closed",f.enabled,true,cx,|s,on,cx|s.change_downloads(cx,|f|f.enabled=on)))
            .child(self.hint("Follow a show with Auto-download new episodes on its page. BlackPearl looks for new episodes once they air, using the show's acquisition plugin, and downloads only the releases it showed you.").mt(px(6.)))
            .child(label_text("Before downloading").mt(px(16.)).mb(px(6.))).child(choices)
            .child(self.hint(if f.countdown{"The notification counts down. Skip stops the download. Review pauses it so you can choose here."}else{"Notifications wait for you. Nothing downloads until you choose Download."}))
            .child(self.switch("desktop","Put an icon on the desktop when new episodes are ready",f.desktop_icon,f.enabled,cx,|s,on,cx|s.change_downloads(cx,|f|f.desktop_icon=on)).mt(px(14.)))
            .when(!self.root.as_deref().is_some_and(crate::acquisition::background::supported),|d|d.child(self.hint("Background checks and desktop alerts are off for this development or custom profile.").mt(px(6.))))
            .child(row().mt(px(14.)).gap(px(8.)).child(self.hint(status).flex_1())
                .child(self.button("check-follow",if checking {"Checking…"}else{"Check now"},f.enabled&&!checking&&has_shows,cx,|s,_,cx|{
                    if let Some(acquisition)=&s.acquisition{acquisition.update(cx,|a,cx|a.check_now(cx));}
                    Ok(())
                })));
        col()
            .child(main)
            .when_some(self.acquisition.as_ref(), |d, acquisition| {
                d.child(crate::acquisition::downloads(acquisition, cx))
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn room_addresses_follow_desktop_validation() {
        for valid in [
            "https://example.com/path",
            "http://localhost:8000",
            "http://[::1]:5000",
        ] {
            assert!(server_url(valid).is_some());
        }
        for invalid in [
            "ftp://localhost",
            "http://example.com",
            "https://example.com/?query",
            "https://example.com/#room",
            "https://user@example.com",
        ] {
            assert!(server_url(invalid).is_none());
        }
    }
    #[test]
    fn metadata_order_and_legacy_null_are_supported() {
        let m: Metadata = serde_json::from_str(r#"{"providers":null,"futureField":10}"#).unwrap();
        assert_eq!(m.order(), ["tmdb", "tvmaze", "wikipedia"]);
        assert_eq!(serde_json::to_value(m).unwrap()["futureField"], 10);
        let m: Metadata = serde_json::from_str(r#"{"providers":["wikipedia","tmdb"]}"#).unwrap();
        assert_eq!(m.order(), ["wikipedia", "tmdb", "tvmaze"]);
        assert!(!m.enabled("tvmaze"));
    }
}
