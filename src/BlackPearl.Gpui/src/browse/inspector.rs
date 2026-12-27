//! File details are read on demand. A path identifies the open panel, so a
//! slow probe finishing after navigation cannot populate a different title.
use super::*;
use serde_json::Value;
use std::process::Stdio;

#[derive(Default)]
pub(super) struct Inspector {
    pub expanded: bool,
    path: Option<String>,
    loading: bool,
    groups: Vec<Group>,
    pub(super) tracks: Option<(String, String)>,
    work: Option<gpui::Task<()>>,
}
impl Inspector {
    pub(super) fn invalidate(&mut self) {
        self.work = None;
        self.path = None;
        self.tracks = None;
        self.groups.clear();
        self.loading = false;
    }
}
struct Group {
    title: String,
    track: Option<(bool, usize)>,
    fields: Vec<(String, String)>,
}
impl Group {
    fn new(title: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            track: None,
            fields: vec![],
        }
    }
    fn add(&mut self, label: &str, value: impl ToString) {
        let s = value.to_string();
        if !s.trim().is_empty() && s != "N/A" && s != "unknown" {
            self.fields
                .push((label.to_owned(), s.chars().take(4000).collect()));
        }
    }
    fn property(&mut self, data: &Value, key: &str, label: &str) {
        match &data[key] {
            Value::String(s) => self.add(label, s),
            Value::Number(n) => self.add(label, n),
            _ => (),
        }
    }
    fn tags(&mut self, data: &Value) {
        if let Some(tags) = data["tags"].as_object() {
            for (key, value) in tags {
                if key == "language" || key == "DURATION" {
                    continue;
                }
                if let Some(value) = value.as_str() {
                    self.add(&key.replace('_', " "), value);
                }
            }
        }
    }
    fn widget(&self, t: Theme) -> Div {
        col()
            .flex_none()
            .w(px(340.))
            .mr(px(36.))
            .mb(px(22.))
            .child(semibold(self.title.clone(), 15., t.ink).mb(px(6.)))
            .children(self.fields.iter().map(|(name, value)| {
                row()
                    .items_start()
                    .my(px(1.))
                    .child(
                        text(name.clone(), 14., t.muted)
                            .w(px(138.))
                            .flex_none()
                            .mr(px(12.)),
                    )
                    .child(
                        text(value.clone(), 14., t.ink)
                            .line_height(px(21.))
                            .flex_1()
                            .min_w_0(),
                    )
            }))
    }
}

fn probe(path: &str) -> Option<Value> {
    let mut command = crate::media_tools::command("ffprobe");
    let output=command.args(["-v","error","-protocol_whitelist","file",
        "-format_whitelist","matroska,webm,mov,mp4,m4a,3gp,3g2,mj2,flv,avi,mpeg,mpegts,asf,ogg,mp3,flac,wav,aac,aiff,ape,wv,opus",
        "-probesize","3000000","-analyzeduration","3000000","-of","json","-show_format","-show_streams","-show_chapters","-i"])
        .arg(path).stdin(Stdio::null()).stderr(Stdio::null()).output().ok()?;
    if !output.status.success() {
        return None;
    }
    serde_json::from_slice(&output.stdout).ok()
}
fn number(data: &Value) -> Option<f64> {
    data.as_str()
        .and_then(|v| v.parse::<f64>().ok())
        .or_else(|| data.as_f64())
        .filter(|v| v.is_finite())
}
fn inspect(path: &str, video: bool) -> (Vec<Group>, crate::player::DetailTracks) {
    let Ok(meta) = std::fs::metadata(path) else {
        return Default::default();
    };
    if !meta.is_file() {
        return Default::default();
    }
    let json = probe(path);
    let data = json.as_ref().unwrap_or(&Value::Null);
    let format = &data["format"];
    let mut general = Group::new("File");
    let ext = path.rsplit_once('.').map(|(_, e)| e).unwrap_or("");
    general.add("Format", format["format_long_name"].as_str().unwrap_or(ext));
    general.add("Size", format!("{} bytes", meta.len()));
    if let Some(seconds) = number(&format["duration"]) {
        general.add("Duration", clock(seconds.round() as i64));
    }
    if let Some(rate) = number(&format["bit_rate"]) {
        general.add("Overall bitrate", format!("{:.0} kb/s", rate / 1000.));
    }
    general.tags(format);
    for (name, date) in [("Modified", meta.modified()), ("Created", meta.created())] {
        if let Ok(date) = date {
            general.add(
                name,
                chrono::DateTime::<chrono::Local>::from(date).format("%Y-%m-%d %H:%M:%S"),
            );
        }
    }
    if json.is_none() {
        general.add(
            "Note",
            "Part of this file couldn't be read, so some details may be missing.",
        );
    }
    let mut groups = vec![general];
    if let Some(streams) = data["streams"].as_array() {
        for (kind, label) in [
            ("video", "Video"),
            ("audio", "Audio"),
            ("subtitle", "Subtitles"),
            ("data", "Data"),
            ("attachment", "Attachment"),
        ] {
            let parts: Vec<_> = streams.iter().filter(|s| s["codec_type"] == kind).collect();
            for (i, s) in parts.iter().enumerate() {
                let mut title = if parts.len() > 1 {
                    format!("{label} {}", i + 1)
                } else {
                    label.to_owned()
                };
                let embedded = video && matches!(kind, "audio" | "subtitle");
                if !embedded
                    && let Some(lang) = s["tags"]["language"].as_str().filter(|&s| s != "und")
                {
                    title.push_str(&format!(" · {}", search::language(lang)));
                }
                let mut group = Group::new(title);
                group.track = embedded.then_some((kind == "audio", i));
                for (key, name) in [
                    ("codec_long_name", "Codec"),
                    ("codec_name", "Codec ID"),
                    ("profile", "Profile"),
                    ("width", "Width"),
                    ("height", "Height"),
                    ("display_aspect_ratio", "Aspect ratio"),
                    ("pix_fmt", "Pixel format"),
                    ("color_space", "Color space"),
                    ("color_transfer", "Transfer"),
                    ("color_primaries", "Color primaries"),
                    ("bits_per_raw_sample", "Bit depth"),
                    ("channels", "Channels"),
                    ("channel_layout", "Channel layout"),
                    ("nb_frames", "Frames"),
                    ("extradata_size", "Data size"),
                ] {
                    group.property(s, key, name);
                }
                if let Some(hz) = number(&s["sample_rate"]) {
                    group.add("Sampling rate", format!("{hz} Hz"));
                }
                if let Some(rate) = number(&s["bit_rate"]) {
                    group.add("Bitrate", format!("{:.0} kb/s", rate / 1000.));
                }
                if let Some((n, d)) = s["avg_frame_rate"].as_str().and_then(|v| v.split_once('/'))
                    && let (Ok(n), Ok(d)) = (n.parse::<f64>(), d.parse::<f64>())
                    && d > 0.
                {
                    group.add("Frame rate", format!("{:.3} fps", n / d));
                }
                if let Some(length) = number(&s["duration"]) {
                    group.add("Duration", clock(length.round() as i64));
                }
                if let Some(roles) = s["disposition"].as_object() {
                    for (flag, value) in roles {
                        if value == 1 {
                            group.add(&flag.replace('_', " "), "Yes");
                        }
                    }
                }
                group.tags(s);
                if !group.fields.is_empty() {
                    groups.push(group);
                }
            }
        }
    }
    if let Some(chapters) = data["chapters"].as_array().filter(|v| !v.is_empty()) {
        let mut group = Group::new("Chapters");
        for (i, chapter) in chapters.iter().enumerate() {
            let name = chapter["tags"]["title"]
                .as_str()
                .map(String::from)
                .unwrap_or_else(|| format!("Chapter {}", i + 1));
            if let Some(start) = number(&chapter["start_time"]) {
                group.add(&clock(start as i64), name);
            }
        }
        groups.push(group);
    }
    let tracks = if video {
        crate::player::DetailTracks::read(std::path::Path::new(path), data)
    } else {
        Default::default()
    };
    (groups, tracks)
}

impl Browse {
    pub(super) fn load_inspector(&mut self, cx: &mut Context<Self>) {
        let Some(item) = self
            .route
            .location
            .detail
            .as_ref()
            .and_then(|id| self.db.by_id.get(id))
            .map(|&i| &self.db.items[i])
            .filter(|m| !m.is_virtual && !m.path.is_empty())
        else {
            self.inspector.invalidate();
            return;
        };
        let video = item.available && !item.is_music();
        if !video && !self.inspector.expanded {
            self.inspector.invalidate();
            return;
        }
        let state = &mut self.inspector;
        if state.path.as_ref() == Some(&item.path) && (state.loading || !state.groups.is_empty()) {
            return;
        }
        let path = item.path.clone();
        state.invalidate();
        state.path = Some(path.clone());
        state.loading = true;
        let library = self.library.clone();
        let worker = cx.background_executor().spawn(async move {
            let (groups, tracks) = inspect(&path, video);
            (path, groups, tracks)
        });
        state.work = Some(cx.spawn(async move |this, cx| {
            let (path, groups, mut tracks) = worker.await;
            if this
                .update(cx, |this, cx| {
                    this.inspector.loading = false;
                    this.inspector.groups = groups;
                    cx.notify();
                })
                .is_err()
            {
                return;
            }
            tracks
                .identify(std::path::Path::new(&path), &library, cx, |tracks, cx| {
                    this.update(cx, |this, cx| {
                        let labels = tracks.labels();
                        if this.inspector.tracks != labels {
                            this.inspector.tracks = labels;
                            for group in &mut this.inspector.groups {
                                if let Some((audio, index)) = group.track {
                                    if let Some(pos) = group.title.find(" · ") {
                                        group.title.truncate(pos);
                                    }
                                    if let Some(code) = tracks.code(audio, index) {
                                        group
                                            .title
                                            .push_str(&format!(" · {}", search::language(code)));
                                    }
                                }
                            }
                            cx.notify();
                        }
                    })
                    .is_ok()
                })
                .await;
        }));
    }
    pub(super) fn inspector_view(&self, m: &MediaItem, cx: &mut Context<Self>) -> Div {
        let t = self.theme;
        let state = &self.inspector;
        col()
            .child(
                disclosure("file-details", "File details", state.expanded, t).on_click(
                    cx.listener(|this, _, _, cx| {
                        this.inspector.expanded = !this.inspector.expanded;
                        this.load_inspector(cx);
                        cx.notify();
                    }),
                ),
            )
            .when(state.expanded, |view| view.child(self.file_contents(m, cx)))
    }

    fn file_contents(&self, m: &MediaItem, cx: &mut Context<Self>) -> Div {
        let t = self.theme;
        let state = &self.inspector;
        let path = m.path.clone();
        let view = col().ml(px(22.)).mt(px(4.)).child(
            text(m.path.clone(), 14., t.ink)
                .py(px(4.))
                .line_height(px(21.))
                .id("copy-location")
                .cursor_pointer()
                .on_click(move |_, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(path.clone()))
                }),
        );
        if state.loading {
            return view.child(text("Reading the file…", 14., t.muted).mt(px(10.)));
        }
        if state.groups.is_empty() {
            return view.child(text("This file can't be read right now. Reconnect its drive, then open File details again.",14.,t.muted).mt(px(10.)));
        }
        let mut copied = m.path.clone();
        for group in &state.groups {
            copied.push_str(&format!("\n\n{}", group.title));
            for (key, value) in &group.fields {
                copied.push_str(&format!("\n{key}: {value}"));
            }
        }
        view.child(
            row()
                .flex_wrap()
                .items_start()
                .mt(px(14.))
                .children(state.groups.iter().map(|g| g.widget(t))),
        )
        .child(
            row()
                .gap(px(8.))
                .flex_wrap()
                .child(
                    control("copy-info", t)
                        .child("Copy details")
                        .on_click(move |_, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(copied.clone()))
                        }),
                )
                .child(
                    control("open-folder", t)
                        .child("Open file location")
                        .on_click(self.emit(BrowseEvent::OpenFolder(m.id.clone()), cx)),
                ),
        )
    }
}
