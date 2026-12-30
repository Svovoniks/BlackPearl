//! Keep the language tags in the streaming menu and the tracks chosen for
//! conversion in sync, including languages identified during local playback.
use super::{Library, MediaItem, Track, Value, json};
use crate::library::language;
use std::{path::Path, sync::LazyLock};

pub(super) fn apply(
    library: &Library,
    item: &MediaItem,
    audio: &mut [Track],
    subtitles: &mut [Track],
) {
    let languages = library.conversion_languages(Path::new(&item.path));
    for (sound, tracks) in [(true, audio), (false, subtitles)] {
        let count = tracks.len();
        for (i, track) in tracks.iter_mut().enumerate() {
            let tag = languages.get(
                sound,
                count,
                i,
                track.stream,
                track.label["language"].as_str(),
            );
            track.label["language"] = json!(tag);
        }
    }
}

// A title can help select an otherwise unknown track. Never advertise that
// guess as a file tag or let it override a tag or a detection.
fn codes(track: &Track) -> impl Iterator<Item = &'static str> {
    let tag = track.label["language"].as_str().and_then(language);
    let title = track.label["title"]
        .as_str()
        .filter(|_| tag.is_none())
        .unwrap_or_default();
    tag.into_iter().chain(
        title
            .split(|c: char| c.is_whitespace() || "[]():,;/".contains(c))
            .filter_map(language),
    )
}

fn title(value: &Value) -> Option<String> {
    static SUFFIX: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(
            r"(?i)(?:\s*·\s*(?:detected|identifying language))?(?:\s*-\s*\[[^\]]+\])?$",
        )
        .unwrap()
    });
    static GENERIC: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"^(?:track(?:\s*\d+)?|detected)$").unwrap());
    let name: String = value.as_str()?.chars().take(256).collect();
    let name = SUFFIX.replace(name.trim(), "").trim().to_lowercase();
    (!name.is_empty() && !GENERIC.is_match(&name)).then_some(name)
}

fn pick(tracks: &[Track], msg: &Value, key: &str, prefs: &Value) -> Option<usize> {
    if let Some(index) = msg[key].as_i64() {
        let explicit = usize::try_from(index).ok().filter(|&i| i < tracks.len());
        if explicit.is_some() || key == "subtitle" {
            return explicit;
        }
    }
    if let Some(hint) = msg[format!("{key}Language")].as_str().and_then(language) {
        let wanted = title(&msg[format!("{key}Title")]);
        let mut matches = tracks
            .iter()
            .enumerate()
            .filter(|(_, t)| codes(t).next() == Some(hint));
        if let Some((index, _)) = matches
            .clone()
            .find(|(_, t)| wanted.is_some() && title(&t.label["title"]) == wanted)
            .or_else(|| matches.next())
        {
            return Some(index);
        }
    }
    for pref in prefs
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        if key == "subtitle" && pref == "off" {
            return None;
        }
        if let Some(index) = tracks
            .iter()
            .position(|t| codes(t).any(|code| code == pref))
        {
            return Some(index);
        }
    }
    tracks
        .iter()
        .position(|t| t.label["default"] == true)
        .or_else(|| (key == "audio" && !tracks.is_empty()).then_some(0))
}

pub(super) fn choose(
    audio: &[Track],
    subtitles: &[Track],
    msg: &Value,
    preferences: &Value,
) -> (Option<usize>, Option<usize>) {
    let chosen = pick(audio, msg, "audio", &preferences["audio"]);
    let rule = chosen
        .and_then(|i| codes(&audio[i]).next())
        .and_then(|lang| {
            preferences["rules"]
                .as_array()?
                .iter()
                .find(|r| r["audio"] == lang)
        });
    let prefs = rule.map_or(&preferences["subtitles"], |r| &r["languages"]);
    (chosen, pick(subtitles, msg, "subtitle", prefs))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::phone::catalog;

    fn track(language: Option<&str>, title: &str) -> Track {
        Track {
            stream: 0,
            external: None,
            label: json!({"language":language,"title":title}),
        }
    }

    #[test]
    fn explicit_tracks_and_episode_hints_precede_preferences_and_subtitle_rules()
    -> anyhow::Result<()> {
        let root = tempfile::tempdir()?;
        let db = Library::open(root.path())?;
        db.set_setting("audioLanguages", "Japanese; jpn, eng")?;
        db.set_setting("subtitleLanguages", "OFF, ger")?;
        db.set_setting(
            "subtitleLanguageRules",
            r#"[{"AudioLanguage":"JPN","Languages":["fre","OFF"]}]"#,
        )?;
        let prefs = catalog::preferences(&db)?;
        assert_eq!(
            prefs,
            json!({"audio":["ja","en"],"subtitles":["off","de"],"rules":[{"audio":"ja","languages":["fr","off"]}]})
        );
        let audio = [
            track(Some("eng"), "Japanese"),
            track(None, "[Japanese]"),
            track(Some("ja-JP"), "Original"),
        ];
        let subtitles = [track(None, "French"), track(Some("fra"), "Full")];
        let pick = |msg| choose(&audio, &subtitles, &msg, &prefs);
        assert_eq!(pick(json!({})), (Some(1), Some(0)));
        assert_eq!(pick(json!({"audioLanguage":"en"})), (Some(0), None));
        assert_eq!(
            pick(
                json!({"audioLanguage":"jpn","audioTitle":"original · detected - [Japanese]",
                        "subtitleLanguage":"fr","subtitleTitle":"full"})
            ),
            (Some(2), Some(1))
        );
        assert_eq!(
            pick(json!({"audio":0,"audioLanguage":"ja","subtitle":1})),
            (Some(0), Some(1))
        );
        assert_eq!(
            pick(json!({"audio":99,"subtitle":-1,"subtitleLanguage":"fr"})),
            (Some(1), None)
        );
        assert_eq!(pick(json!({"subtitle":99})), (Some(1), None));
        Ok(())
    }
}
