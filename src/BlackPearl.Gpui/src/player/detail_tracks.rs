//! Details and playback use the same language detector and ordinal cache.
//! Keep one entry per stream even if two tracks have the same language.
use super::{
    detection::Detector,
    native::{LanguageStatus, Track, bitmap_subtitle},
};
use crate::library::{Library, language, subtitle_files};
use serde_json::Value;
use std::path::Path;

#[derive(Default)]
pub(crate) struct DetailTracks {
    pub(super) audio: Vec<Track>,
    pub(super) subtitles: Vec<Track>,
}

fn describe(t: &Track) -> String {
    let mut name = language(&t.language)
        .and_then(|code| {
            isolang::Language::from_639_1(code).or_else(|| isolang::Language::from_639_3(code))
        })
        .map(|lang| lang.to_name())
        .unwrap_or("Unknown language")
        .to_owned();
    if !t.label.is_empty() && !name.eq_ignore_ascii_case(&t.label) {
        if !t.label.starts_with("(forced)") {
            name.push_str(" –");
        }
        name.push(' ');
        name.push_str(&t.label);
    }
    name.push_str(match (t.external.is_some(), t.status) {
        (true, LanguageStatus::Detected) => " (detected, file)",
        (true, _) => " (file)",
        (_, LanguageStatus::Detected) => " (detected)",
        (_, LanguageStatus::Pending) => " · identifying…",
        _ => "",
    });
    name
}

impl DetailTracks {
    pub(super) fn embedded(file: &Path, data: &Value) -> Self {
        let mut result = Self::default();
        for s in data["streams"].as_array().into_iter().flatten() {
            let list = match s["codec_type"].as_str() {
                Some("audio") => &mut result.audio,
                Some("subtitle") => &mut result.subtitles,
                _ => continue,
            };
            let code = s["tags"]["language"]
                .as_str()
                .and_then(language)
                .unwrap_or_default();
            let mut label = s["tags"]["title"]
                .as_str()
                .unwrap_or_default()
                .trim()
                .to_owned();
            if s["disposition"]["forced"] == 1 {
                if !label.is_empty() {
                    label.push(' ');
                }
                label.push_str("(forced)");
            }
            list.push(Track {
                id: list.len() as i64 + 1,
                status: LanguageStatus::Tagged,
                selected: false,
                language: code.to_owned(),
                label,
                external: None,
                bitmap: bitmap_subtitle(s["codec_name"].as_str().unwrap_or_default()),
            });
        }
        if let Some(headers) = crate::library::track_headers(file) {
            Track::apply_headers(&mut result.audio, true, &headers);
            Track::apply_headers(&mut result.subtitles, false, &headers);
        }
        result
    }

    pub fn read(file: &Path, data: &Value) -> Self {
        let mut result = Self::embedded(file, data);
        for path in subtitle_files(file) {
            result.subtitles.push(Track {
                id: result.subtitles.len() as i64 + 1,
                status: LanguageStatus::Unknown,
                selected: false,
                language: String::new(),
                label: String::new(),
                bitmap: matches!(
                    path.extension()
                        .and_then(|e| e.to_str())
                        .map(str::to_ascii_lowercase)
                        .as_deref(),
                    Some("idx" | "sub" | "sup")
                ),
                external: Some(path.to_string_lossy().into_owned()),
            });
        }
        result
    }

    pub(crate) fn code(&self, audio: bool, index: usize) -> Option<&'static str> {
        let tracks = if audio { &self.audio } else { &self.subtitles };
        language(&tracks.get(index)?.language)
    }

    pub fn labels(&self) -> Option<(String, String)> {
        let join = |tracks: &[Track]| {
            if tracks.is_empty() {
                "None".to_owned()
            } else {
                tracks.iter().map(describe).collect::<Vec<_>>().join(", ")
            }
        };
        (!self.audio.is_empty() || !self.subtitles.is_empty())
            .then(|| (join(&self.audio), join(&self.subtitles)))
    }

    // Dropping this future on navigation also drops both detectors, which
    // signals their local FFmpeg, OCR and speech workers to stop.
    pub async fn identify(
        &mut self,
        file: &Path,
        library: &Library,
        cx: &mut gpui::AsyncApp,
        mut publish: impl FnMut(&Self, &mut gpui::AsyncApp) -> bool,
    ) {
        let mut audio = Detector::new(file.into(), true);
        let mut subtitles = Detector::new(file.into(), false);
        loop {
            audio.enrich(&mut self.audio, Some(library));
            subtitles.enrich(&mut self.subtitles, Some(library));
            if !publish(self, cx) || (!audio.running() && !subtitles.running()) {
                break;
            }
            cx.background_executor()
                .timer(std::time::Duration::from_millis(180))
                .await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn preserves_duplicate_languages_roles_and_external_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("Harbour.mkv");
        std::fs::write(dir.path().join("Harbour.ru.srt"), "").unwrap();
        let mut tracks = DetailTracks::read(
            &path,
            &json!({"streams":[
                {"codec_type":"audio","tags":{"language":"eng"}},
                {"codec_type":"audio","tags":{"language":"eng","title":"Commentary"}},
                {"codec_type":"subtitle","tags":{"language":"spa"},"disposition":{"forced":1}},
                {"codec_type":"video"}
            ]}),
        );
        Detector::new(path, false).enrich(&mut tracks.subtitles, None);
        assert_eq!(
            tracks.labels(),
            Some((
                "English, English – Commentary".into(),
                "Spanish (forced), Russian (file)".into()
            ))
        );
        assert!(DetailTracks::default().labels().is_none());
    }
}

#[cfg(test)]
mod container_tests;
