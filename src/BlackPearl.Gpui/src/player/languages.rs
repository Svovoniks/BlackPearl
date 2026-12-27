use super::native::{LanguageStatus, Track};
use serde::Deserialize;

#[derive(Default)]
pub(super) struct Preferences {
    pub audio: Vec<String>,
    subtitles: Vec<String>,
    rules: Vec<Rule>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Rule {
    #[serde(alias = "AudioLanguage")]
    audio_language: String,
    #[serde(alias = "Languages")]
    languages: Vec<String>,
}

use crate::library::language as code;

pub fn label(track: &Track) -> String {
    use isolang::Language;
    let title = track.label.trim();
    let raw = track.language.trim();
    let base = title.strip_suffix(" · und").unwrap_or(title);
    let base = if base.is_empty() || base == "und" {
        "Track"
    } else {
        base
    };
    match track.status {
        LanguageStatus::Pending => return format!("{base} · identifying language"),
        LanguageStatus::Unknown => return format!("{base} - [Unknown language]"),
        _ => (),
    }
    let language = code(raw)
        .and_then(|code| Language::from_639_1(code).or_else(|| Language::from_639_3(code)));
    let Some(name) = language.map(|language| language.to_name()) else {
        return title.to_owned();
    };
    if track.status == LanguageStatus::Named {
        return format!("{base} - [{name}]");
    }
    if track.status == LanguageStatus::Detected {
        let generic = base == "Track"
            || base
                .strip_prefix("Track ")
                .is_some_and(|s| s.parse::<i64>().is_ok());
        return if generic {
            format!("Detected - [{name}]")
        } else {
            format!("{base} · detected - [{name}]")
        };
    }
    let title = title.strip_suffix(&format!(" · {raw}")).unwrap_or(title);
    let bare = title
        .rsplit_once('.')
        .filter(|(_, ext)| matches!(*ext, "srt" | "ass" | "vtt" | "ssa" | "sub"))
        .map_or(title, |(base, _)| base);
    if title
        .strip_prefix("Track ")
        .is_some_and(|s| s.parse::<i64>().is_ok())
    {
        return format!("{name} · detected");
    }
    if title.is_empty() || bare.eq_ignore_ascii_case(name) || bare.eq_ignore_ascii_case(raw) {
        return name.to_owned();
    }
    if title.to_lowercase().contains(&name.to_lowercase()) {
        return title.to_owned();
    }
    if let Some(rest) = title
        .strip_prefix(raw)
        .and_then(|text| text.strip_prefix(' '))
    {
        return format!("{name} {rest}");
    }
    format!("{title} · {name}")
}

/// The desktop controls lead with the language and display track metadata
/// in a muted second field. Keep full labels for the detector and its logs.
pub fn parts(track: &Track) -> (String, String) {
    use isolang::Language;
    let label = label(track);
    let (name, title) =
        if let Some((title, name)) = label.strip_suffix(']').and_then(|s| s.rsplit_once(" - [")) {
            (name.trim(), title.trim())
        } else if let Some(language) = code(&track.language)
            .and_then(|s| Language::from_639_1(s).or_else(|| Language::from_639_3(s)))
        {
            let name = language.to_name();
            let title = label
                .strip_suffix(&format!(" · {name}"))
                .or_else(|| label.strip_prefix(name).and_then(|s| s.strip_prefix(' ')))
                .unwrap_or(&label);
            (name, title.trim_start_matches("· "))
        } else {
            return (label, String::new());
        };
    let generic = title.eq_ignore_ascii_case(name)
        || title.eq_ignore_ascii_case("track")
        || title
            .to_ascii_lowercase()
            .strip_prefix("track ")
            .is_some_and(|s| s.parse::<u32>().is_ok());
    (
        name.to_owned(),
        if generic {
            String::new()
        } else {
            title.to_owned()
        },
    )
}

fn matches(track: &Track, preferred: &str) -> bool {
    if let Some(language) = code(&track.language) {
        return language == preferred;
    }
    track.label.split(|c: char| !c.is_alphabetic()).any(|part| {
        code(part) == Some(preferred)
            || isolang::Language::from_639_1(preferred)
                .is_some_and(|lang| lang.to_name().eq_ignore_ascii_case(part))
    })
}

fn list(text: &str) -> Vec<String> {
    text.split([',', ';', '\r', '\n'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| code(s).unwrap_or(s).to_lowercase())
        .collect()
}

impl Preferences {
    pub fn new(audio: &str, subtitles: &str, rules_json: &str) -> Self {
        Self {
            audio: list(audio),
            subtitles: list(subtitles),
            rules: serde_json::from_str(rules_json).unwrap_or_default(),
        }
    }
    pub fn subtitle_codes(&self) -> String {
        self.subtitles
            .iter()
            .filter(|s| s.as_str() != "off")
            .cloned()
            .collect::<Vec<_>>()
            .join(",")
    }
    pub fn pick_audio<'a>(&self, tracks: &'a [Track]) -> Option<&'a Track> {
        self.audio
            .iter()
            .find_map(|lang| tracks.iter().find(|t| matches(t, lang)))
            .or_else(|| tracks.iter().find(|t| t.selected))
    }
    pub fn pick_subtitles(&self, audio: Option<&Track>, tracks: &[Track]) -> Option<i64> {
        let prefs = self
            .rules
            .iter()
            .find(|rule| audio.is_some_and(|t| matches(t, &rule.audio_language)))
            .map(|rule| &rule.languages)
            .unwrap_or(&self.subtitles);
        prefs.iter().find_map(|lang| {
            if lang == "off" {
                return Some(-1);
            }
            tracks.iter().find(|t| matches(t, lang)).map(|t| t.id)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn track(id: i64, language: &str, label: &str) -> Track {
        Track {
            status: Default::default(),
            id,
            bitmap: false,
            external: None,
            language: language.into(),
            label: label.into(),
            selected: false,
        }
    }
    #[test]
    fn pills_lead_with_the_language_and_omit_repeated_titles() {
        for (language, title, expected) in [
            ("eng", "English · eng", ("English", "")),
            ("en", "English 5.1", ("English", "5.1")),
            ("eng", "Commentary · eng", ("English", "Commentary")),
            ("und", "Track 1 - [French]", ("French", "")),
            ("und", "Commentary - [French]", ("French", "Commentary")),
            ("", "Track 2", ("Track 2", "")),
        ] {
            let (name, detail) = parts(&track(1, language, title));
            assert_eq!((name.as_str(), detail.as_str()), expected);
        }
    }
    #[test]
    fn language_priorities_and_per_audio_rules() {
        let choices = Preferences::new(
            "ja, en",
            "de, off, fr",
            r#"[{"audioLanguage":"ja","languages":["en","off"]}]"#,
        );
        let audio = [track(1, "eng", ""), track(2, "jpn", "")];
        let subs = [track(3, "und", "English [SDH]"), track(4, "fre", "")];
        assert_eq!(choices.pick_audio(&audio).unwrap().id, 2);
        assert_eq!(choices.pick_subtitles(Some(&audio[1]), &subs), Some(3));
        assert_eq!(choices.pick_subtitles(Some(&audio[0]), &subs), Some(-1));
        assert!(matches(&subs[1], "fr"));
        assert!(matches(&track(7, "nb-NO", ""), "no"));
        assert_eq!(label(&track(8, "deu", "German · deu")), "German");
        assert_eq!(label(&track(9, "en", "en.srt")), "English");
        assert_eq!(label(&track(10, "", "Track 10")), "Track 10");
    }
}

// A numerical track id belongs to just one file. Keep the manually chosen
// language and title for the show until the app exits, as in SessionTracks.cs.
#[derive(Clone, Debug)]
enum Choice {
    Off,
    Track {
        language: Option<&'static str>,
        title: Option<String>,
    },
}

fn track_title(track: &Track) -> Option<String> {
    let title = track.label.split(" · ").next()?.trim().to_lowercase();
    let generic = title.is_empty()
        || title == "track"
        || title == "detected"
        || title
            .strip_prefix("track ")
            .is_some_and(|s| s.parse::<u32>().is_ok());
    (!generic).then(|| title.chars().take(256).collect())
}
impl Choice {
    fn from_track(track: &Track) -> Self {
        Self::Track {
            language: code(&track.language),
            title: track_title(track),
        }
    }
    fn find(&self, tracks: &[Track]) -> Option<i64> {
        let Self::Track { language, title } = self else {
            return Some(-1);
        };
        let name_matches = |t: &&Track| title.is_some() && &track_title(t) == title;
        if let Some(language) = language {
            let mut candidates = tracks.iter().filter(|t| matches(t, language));
            candidates
                .clone()
                .find(name_matches)
                .or_else(|| candidates.next())
                .map(|t| t.id)
        } else {
            tracks.iter().find(name_matches).map(|t| t.id)
        }
    }
}

#[derive(Default)]
pub(super) struct SessionTracks {
    shows: std::collections::HashMap<String, [Option<Choice>; 2]>,
}

impl SessionTracks {
    pub fn remember(&mut self, show: Option<&str>, subtitles: bool, id: i64, tracks: &[Track]) {
        let Some(show) = show else { return };
        let choice = if subtitles && id < 0 {
            Choice::Off
        } else if let Some(track) = tracks.iter().find(|t| t.id == id) {
            Choice::from_track(track)
        } else {
            return;
        };
        self.shows.entry(show.to_owned()).or_default()[usize::from(subtitles)] = Some(choice);
    }
    pub(super) fn remember_asset(
        &mut self,
        show: Option<&str>,
        id: &str,
        assets: &[(String, String, String)],
        tracks: &[Track],
    ) {
        let Some(show) = show else { return };
        let Some((_, name, source)) = assets.iter().find(|(key, _, _)| key == id) else {
            return;
        };
        if let Some(track) = tracks.iter().find(|t| t.external.as_ref() == Some(source)) {
            self.remember(Some(show), true, track.id, tracks);
        } else if let Some(language) = crate::library::subtitle_language(std::path::Path::new(name))
        {
            self.shows.entry(show.to_owned()).or_default()[1] = Some(Choice::Track {
                language: Some(language),
                title: None,
            });
        }
    }

    pub fn selected(&self, show: Option<&str>, subtitles: bool, tracks: &[Track]) -> Option<i64> {
        self.shows.get(show?)?[usize::from(subtitles)]
            .as_ref()?
            .find(tracks)
    }
}

#[cfg(test)]
mod session_tests {
    use super::*;
    fn track(id: i64, name: &str, lang: &str) -> Track {
        Track {
            status: Default::default(),
            id,
            bitmap: false,
            external: None,
            selected: false,
            label: name.into(),
            language: lang.into(),
        }
    }
    #[test]
    fn manual_choices_follow_the_show_and_survive_track_renumbering() {
        let mut session = SessionTracks::default();
        let show = Some("show");
        session.remember(show, false, 1, &[track(1, "Full", "eng")]);
        session.remember(show, true, -1, &[]);
        let tracks = [
            track(1, "Full", "de"),
            track(2, "Commentary", "en"),
            track(4, "Full", "en"),
        ];
        assert_eq!(session.selected(show, false, &tracks), Some(4));
        assert_eq!(session.selected(show, false, &tracks[..2]), Some(2));
        assert_eq!(session.selected(show, false, &tracks[..1]), None);
        assert_eq!(session.selected(show, true, &tracks), Some(-1));
        assert_eq!(session.selected(None, true, &tracks), None);
        assert_eq!(session.selected(Some("another"), false, &tracks), None);
        session.remember(show, false, 9, &[track(9, "Track 9", "")]);
        assert_eq!(
            session.selected(show, false, &[track(9, "Track 9", "")]),
            None
        );
    }
}
