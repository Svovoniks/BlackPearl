mod info;
mod single;
use super::*;
use crate::player::{
    ControlHover, HIDE_CONTROLS, HIDE_CURSOR,
    native::{Command, Options, Session},
    output_size,
};
use futures_util::FutureExt;

const TRACK_INSET: f32 = 28.;
const TRANSITION: Duration = Duration::from_millis(360);
const LAST_FRAME_HOLD: Duration = Duration::from_secs(2);

// Keep the incoming picture fully lit and slide it over the old frame
// as that frame fades into the viewer's black background.
fn slide_layers(progress: f32) -> (f32, f32) {
    let opacity = 1. - progress;
    (opacity.powi(3), opacity)
}

struct Slide {
    frame: Arc<RenderImage>,
    video: Option<Session>,
    aspect: Option<f32>,
}

type Load = Task<Option<Slide>>;

// A paused decoder owns the first real video frame. Don't reserve a decoder
// per item on long runs of videos. Other slots hold decoded photos.
#[derive(Default)]
struct Preloads {
    items: HashMap<String, Load>,
}

impl Preloads {
    fn prepare(
        &mut self,
        files: &[Entry],
        order: &[usize],
        at: usize,
        frame: &Preview,
        mut load: impl FnMut(&Entry) -> Load,
    ) {
        let n = order.len();
        let current = &files[order[at]];
        let mut video = false;
        let nearby = [1, 2, 3, n - 1]
            .into_iter()
            .filter(|&offset| offset < n && offset != 0)
            .map(|offset| &files[order[(at + offset) % n]])
            .filter(|entry| {
                if entry.kind != Kind::Video {
                    return true;
                }
                if video {
                    return false;
                }
                video = true;
                true
            })
            .collect::<Vec<_>>();
        self.items
            .retain(|id, _| nearby.iter().any(|e| e.preview_key().as_ref() == id));
        if current.kind == Kind::Photo
            && let Some(frame) = frame
        {
            self.items.insert(
                current.id.clone(),
                Task::ready(Some(Slide {
                    frame: frame.clone(),
                    video: None,
                    aspect: None,
                })),
            );
        }
        for entry in nearby {
            self.items
                .entry(entry.preview_key().into_owned())
                .or_insert_with(|| load(entry));
        }
    }
}

fn load_slide(
    entry: &Entry,
    library: &Library,
    size: (u32, u32),
    priority: Priority,
    cx: &Context<Shell>,
) -> Load {
    let entry = entry.clone();
    let db = library.clone();
    let executor = cx.background_executor().clone();
    cx.background_executor()
        .spawn_with_priority(priority, async move {
            entry.validate(&db).ok()?;
            if entry.kind == Kind::Photo {
                return Some(Slide {
                    frame: decode(&entry, &db, true)?,
                    video: None,
                    aspect: None,
                });
            }
            // Start paused before loading the file, so no sound or time can leak
            // from a speculative decoder, even when the UI is busy.
            let session = Session::start(Options {
                path: entry.path,
                paused: true,
                start_ms: entry.match_ms.unwrap_or(0),
                volume: 0,
                muted: true,
                width: size.0,
                height: size.1,
                audio_languages: String::new(),
                subtitle_languages: String::new(),
                subtitles: false,
                #[cfg(test)]
                silent: false,
            })
            .ok()?;
            let start = Instant::now();
            let mut aspect = None;
            loop {
                let updates = session.take();
                if updates.error.is_some()
                    || session.finished()
                    || start.elapsed() >= Duration::from_secs(30)
                {
                    return None;
                }
                if let Some(state) = updates.state {
                    aspect = state.aspect.or(aspect);
                }
                if let Some(frame) = updates.frame {
                    return Some(Slide {
                        frame: video_frame(frame)?,
                        video: Some(session),
                        aspect,
                    });
                }
                executor.timer(Duration::from_millis(15)).await;
            }
        })
}

fn video_frame(frame: crate::player::native::Frame) -> Preview {
    let pixels = image::RgbaImage::from_raw(frame.width, frame.height, frame.bgra)?;
    Some(Arc::new(RenderImage::new([image::Frame::new(pixels)])))
}

// Fade the incoming image's side or top bars along with it, so changing
// aspect ratios never leaves the old image visible beyond the new one.
fn letterbox(size: Size<DevicePixels>, progress: f32) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            let fitted = ObjectFit::Contain.get_bounds(bounds, size);
            let inset = fitted.origin - bounds.origin;
            window.paint_quad(
                outline(bounds, black().opacity(progress), BorderStyle::Solid).border_widths(
                    Edges {
                        top: inset.y,
                        bottom: inset.y,
                        left: inset.x,
                        right: inset.x,
                    },
                ),
            );
        },
    )
    .absolute()
    .size_full()
}

struct Advance {
    at: usize,
    load: Load,
}

pub(super) struct Viewer {
    pub(super) files: Arc<[Entry]>,
    order: Vec<usize>,
    at: usize,
    show: bool,
    single: single::Single,
    paused: bool,
    muted: bool,
    frame: Preview,
    preloads: Preloads,
    advance: Option<Advance>,
    playback: Option<Task<()>>,
    video: Option<Session>,
    aspect: Option<f32>,
    position: i64,
    duration: i64,
    seeking: bool,
    ready: Option<Instant>,
    outgoing: Preview,
    elapsed: Duration,
    sample: Instant,
    error: bool,
    ended: bool,
    controls: Instant,
    cursor_idle: bool,
    over_controls: ControlHover,
    visible: bool,
    revision: u64,
}

impl Viewer {
    pub(super) fn begin_slideshow(&mut self, mut files: Vec<Entry>, prefs: &Preferences) {
        let selected = &self.files[self.order[self.at]];
        let mut order = prefs.sequence(&files);
        if let Some(start) = order.iter().position(|&i| files[i].id == selected.id) {
            order.rotate_left(start);
        } else {
            // The file disappeared during the scan. Keep its displayed frame.
            order.insert(0, files.len());
            files.push(selected.clone());
        }
        self.files = files.into();
        self.order = order;
        self.at = 0;
        self.show = true;
        self.single = single::Single::default();
        self.sample = Instant::now();
        self.elapsed = Duration::ZERO;
        self.reveal();
    }
    pub(super) fn prepare_neighbors(&mut self, library: &Library, w: &Window, cx: &Context<Shell>) {
        if self.ready.is_none() {
            return;
        }
        let size = output_size(w);
        self.preloads
            .prepare(&self.files, &self.order, self.at, &self.frame, |entry| {
                load_slide(entry, library, size, Priority::Low, cx)
            });
    }

    fn load(&mut self, at: usize, db: &Library, w: &Window, cx: &Context<Shell>) -> Load {
        if let Some(pending) = self.advance.take().filter(|p| p.at == at) {
            return pending.load;
        }
        let entry = self.files[self.order[at]].clone();
        let job = self
            .preloads
            .items
            .remove(entry.preview_key().as_ref())
            .unwrap_or_else(|| load_slide(&entry, db, output_size(w), Priority::High, cx));
        let db = db.clone();
        cx.background_executor()
            .spawn_with_priority(Priority::High, async move {
                let slide = job.await?;
                // Preloading must not bypass a later exclusion or a replaced file.
                entry.validate(&db).ok()?;
                Some(slide)
            })
    }

    fn finish_transition(&mut self, cx: &mut Context<Shell>) {
        if let Some(frame) = self.outgoing.take() {
            cx.drop_image(frame, None);
            cx.notify();
        }
    }

    fn reset_slide(&mut self, at: usize, animate: bool, cx: &mut Context<Shell>) {
        self.finish_transition(cx);
        // Keep only the old pixels. A replaced video's player can stop now.
        if animate && !cx.reduce_motion() {
            self.outgoing = self.frame.take();
        }
        self.at = at;
        self.video = None;
        self.aspect = None;
        self.position = 0;
        self.duration = 0;
        self.seeking = false;
        self.paused = false;
        self.ended = false;
        self.error = false;
        self.ready = None;
        self.elapsed = Duration::ZERO;
    }

    fn present(&mut self, slide: Option<Slide>, volume: u8, cx: &mut Context<Shell>) {
        if let Some(slide) = slide {
            self.aspect = slide.aspect;
            self.accept(Some(slide.frame), cx);
            if let Some(video) = slide.video {
                video.send(Command::Volume(volume));
                video.send(Command::Muted(self.muted));
                if !self.paused {
                    video.send(Command::Pause(false));
                }
                self.video = Some(video);
            }
        } else {
            self.accept(None, cx);
        }
    }
    fn release(&mut self, cx: &mut Context<Shell>) {
        self.finish_transition(cx);
        self.video = None;
        if let Some(frame) = self.frame.take() {
            cx.drop_image(frame, None);
        }
    }
    fn reveal(&mut self) {
        self.visible = true;
        self.controls = Instant::now();
        self.cursor_idle = false;
    }
    fn defer_advance(&mut self) {
        // Reuse the decode on resume, but pass through the file check again.
        if let Some(next) = self.advance.take() {
            let key = self.files[self.order[next.at]].preview_key();
            self.preloads.items.insert(key.into_owned(), next.load);
        }
    }

    fn seek(&mut self, position: i64) {
        if self.duration <= 0 {
            return;
        }
        self.defer_advance();
        if let Some(video) = &self.video {
            self.position = position.clamp(0, self.duration - 1);
            video.send(Command::Seek(self.position));
            // mpv can pause at EOF mid-drag, when tick deliberately ignores
            // the end event. Resume on seek unless the user paused playback.
            if !self.paused {
                video.send(Command::Pause(false));
            }
            self.ended = false;
            self.reveal();
        }
    }
    fn seek_at(&mut self, x: Pixels, w: &Window) {
        let fraction = (x - px(TRACK_INSET)) / (w.viewport_size().width - px(2. * TRACK_INSET));
        self.seek((fraction as f64 * self.duration as f64) as i64);
    }
    fn accept(&mut self, frame: Preview, cx: &mut Context<Shell>) {
        if let Some(previous) = std::mem::replace(&mut self.frame, frame) {
            cx.drop_image(previous, None);
        }
        self.error = self.frame.is_none();
        if self.ready.is_none() {
            self.ready = Some(Instant::now());
            self.sample = Instant::now();
        }
        cx.notify();
    }
    fn tick(&mut self, seconds: u64, cx: &mut Context<Shell>) -> bool {
        if self.outgoing.is_some() && self.ready.is_some_and(|t| t.elapsed() >= TRANSITION) {
            self.finish_transition(cx);
        }
        if let Some(video) = &self.video {
            let changes = video.take();
            if changes.error.is_some() || video.finished() {
                self.video = None;
                self.accept(None, cx);
            } else {
                if let Some(frame) = changes.frame {
                    self.accept(video_frame(frame), cx);
                }
                if let Some(state) = &changes.state
                    && state.ready
                {
                    if state.aspect.is_some() && self.aspect != state.aspect {
                        self.aspect = state.aspect;
                        cx.notify();
                    }
                    if self.duration != state.duration
                        || (!self.seeking && self.position != state.position && !state.ended)
                    {
                        cx.notify();
                    }
                    self.duration = state.duration;
                    if !self.seeking {
                        // The last frame starts just before the actual end of the clip.
                        self.position = if state.ended {
                            state.duration
                        } else {
                            state.position
                        };
                    }
                }
                if changes.state.is_some_and(|s| s.ended) && !self.seeking && !self.ended {
                    self.ended = true;
                    // mpv keeps the last frame. Start the slideshow clock here,
                    // once, even if later samples still report end of file.
                    self.elapsed = Duration::ZERO;
                    self.sample = Instant::now();
                    if !self.show {
                        self.paused = true;
                        self.reveal();
                    }
                    cx.notify();
                }
            }
        }
        if !self.show && (self.single_pinned() || self.error || self.ready.is_none()) {
            return false;
        }
        if self.show && (self.ready.is_some() || self.ended) && !self.paused {
            self.elapsed += self.sample.elapsed();
        }
        let idle = self.controls.elapsed();
        if !self.cursor_idle && idle >= HIDE_CURSOR {
            self.cursor_idle = true;
            cx.notify();
        }
        if self.visible
            && !self.paused
            && !self.seeking
            && idle >= HIDE_CONTROLS
            && !self.over_controls.active()
        {
            self.visible = false;
            cx.notify();
        }
        self.sample = Instant::now();
        if !self.show || self.paused {
            return false;
        }
        if self.ended {
            return self.elapsed >= LAST_FRAME_HOLD;
        }
        self.video.is_none()
            && self.elapsed >= Duration::from_secs(if self.error { 2 } else { seconds })
    }
}

impl Shell {
    pub(in crate::shell) fn close_camera_viewer(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if let Some(mut v) = self.camera.viewer.take() {
            self.camera.preparing = None;
            v.release(cx);
            if w.is_fullscreen() {
                w.toggle_fullscreen();
            }
            w.focus(&self.focus, cx);
            cx.notify();
        }
    }
    pub(super) fn start_camera(
        &mut self,
        files: Arc<[Entry]>,
        selected: Option<usize>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let c = &mut self.camera;
        let order = if selected.is_some() {
            Preferences::default().sequence(&files)
        } else {
            c.prefs.sequence(&files)
        };
        if order.is_empty() {
            return;
        }
        let at = selected
            .and_then(|i| order.iter().position(|&idx| idx == i))
            .unwrap_or_default();
        if self.playback.title.is_some() && !self.playback.room {
            self.player.update(cx, |p, cx| p.set_paused(true, cx));
        }
        c.preparing = None;
        c.pause_warming();
        c.viewer = Some(Viewer {
            files,
            order,
            at,
            show: selected.is_none(),
            single: single::Single::default(),
            paused: false,
            muted: c.prefs.muted,
            frame: None,
            preloads: Preloads::default(),
            advance: None,
            playback: None,
            video: None,
            aspect: None,
            position: 0,
            duration: 0,
            seeking: false,
            ready: None,
            outgoing: None,
            elapsed: Duration::ZERO,
            sample: Instant::now(),
            error: false,
            ended: false,
            controls: Instant::now(),
            cursor_idle: false,
            over_controls: ControlHover::default(),
            visible: true,
            revision: 0,
        });
        w.focus(&self.focus, cx);
        self.camera_show(w, cx);
    }

    pub(super) fn camera_show(&mut self, w: &Window, cx: &mut Context<Self>) {
        let c = &mut self.camera;
        let Some(v) = c.viewer.as_mut() else {
            return;
        };
        c.preparing = None;
        // Avoid painting the old pixels a second time just to update the
        // counter when this frame only needs its final file check.
        let cached = v
            .preloads
            .items
            .get(v.files[v.order[v.at]].preview_key().as_ref())
            .is_some_and(Task::is_ready);
        let open = v.load(v.at, &self.library, w, cx);
        v.reset_slide(v.at, false, cx);
        c.slide += 1;
        v.revision = c.slide;
        v.reset_single(&self.library, cx);
        let rev = v.revision;
        // Replacing this task stops waiting for skipped slides on rapid key presses.
        v.playback = Some(cx.spawn_in(w, async move |this, cx| {
            let result = open.await;
            let waiting = this.update_in(cx, |s, w, cx| {
                let v = s.camera.viewer.as_mut().filter(|v| v.revision == rev)?;
                v.present(result, s.player.read(cx).volume(), cx);
                v.prepare_neighbors(&s.library, w, cx);
                Some(v.video.is_some())
            });
            let Ok(Some(mut fast)) = waiting else {
                return;
            };
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(if fast { 15 } else { 60 }))
                    .await;
                let tick = this.update_in(cx, |s, w, cx| {
                    let c = &mut s.camera;
                    let v = c.viewer.as_mut().filter(|v| v.revision == rev)?;
                    let was_visible = v.visible;
                    let advance = v.tick(SECONDS[c.prefs.duration], cx);
                    // Both layouts remove their buttons on idle. Keep the
                    // key event path alive before the focused button leaves.
                    if was_visible
                        && !v.visible
                        && s.confirmation.is_none()
                        && s.focus.contains_focused(w, cx)
                    {
                        w.focus(&s.focus, cx);
                    }
                    if advance {
                        // Keep the outgoing slide, title and position until the next
                        // frame is decoded and validated. No UI thread waits on I/O.
                        let after = if let Some(next) = v.advance.take() {
                            if !next.load.is_ready() {
                                v.advance = Some(next);
                                return Some(true);
                            }
                            if let Some(slide) = next.load.now_or_never().flatten() {
                                v.reset_slide(next.at, c.prefs.transition != 2, cx);
                                v.present(Some(slide), s.player.read(cx).volume(), cx);
                                v.prepare_neighbors(&s.library, w, cx);
                                return Some(v.video.is_some());
                            }
                            // A missing or unreadable file shouldn't blank the
                            // screen. Stop if a whole cycle failed.
                            if next.at == v.at {
                                s.close_camera_viewer(w, cx);
                                return None;
                            }
                            next.at
                        } else {
                            v.at
                        };
                        if after + 1 == v.order.len() && !c.prefs.repeat {
                            s.close_camera_viewer(w, cx);
                            return None;
                        }
                        let at = (after + 1) % v.order.len();
                        v.advance = Some(Advance {
                            at,
                            load: v.load(at, &s.library, w, cx),
                        });
                    }
                    Some(v.video.is_some() || v.advance.is_some())
                });
                let Ok(Some(next)) = tick else {
                    break;
                };
                fast = next;
            }
        }));
        if !cached {
            cx.notify();
        }
    }

    fn camera_step(&mut self, dir: isize, w: &mut Window, cx: &mut Context<Self>) {
        let Some(v) = self.camera.viewer.as_mut() else {
            return;
        };
        v.reveal();
        v.at = (v.at as isize + dir).rem_euclid(v.order.len() as isize) as usize;
        // Switching file types can remove the focused playback or zoom button.
        w.focus(&self.focus, cx);
        self.camera_show(w, cx);
    }

    fn camera_toggle(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(v) = self.camera.viewer.as_mut() else {
            return;
        };
        v.reveal();
        if v.ended && !v.show && v.duration > 0 {
            v.paused = false;
            v.seek(0);
        } else if v.ended && !v.show {
            self.camera_show(w, cx);
        } else if !v.show && !v.is_video() {
            self.camera_slideshow(w, cx);
        } else {
            v.paused = !v.paused;
            v.defer_advance();
            if let Some(video) = &v.video
                && !v.ended
            {
                video.send(Command::Pause(v.paused));
            }
        }
        cx.notify();
    }
    fn camera_mute(&mut self, cx: &mut Context<Self>) {
        if let Some(v) = self.camera.viewer.as_mut() {
            v.muted = !v.muted;
            v.reveal();
            if let Some(video) = &v.video {
                video.send(Command::Muted(v.muted));
            }
            cx.notify();
        }
    }
    pub(in crate::shell) fn camera_key(
        &mut self,
        key: &Keystroke,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.camera.menu.is_some() {
            return self.camera_menu_key(key, w, cx);
        }
        if self.single_key(key, w, cx) {
            return true;
        }
        if !self.camera.viewing() || key.modifiers.modified() {
            return false;
        }
        match key.key.as_str() {
            "left" => self.camera_step(-1, w, cx),
            "right" => self.camera_step(1, w, cx),
            "up" | "down" => {
                if let Some(v) = self.camera.viewer.as_mut() {
                    v.seek(v.position + if key.key == "up" { 10000 } else { -10000 });
                    cx.notify();
                }
            }
            "space" => self.camera_toggle(w, cx),
            "m" => self.camera_mute(cx),
            "f" | "f11" => w.toggle_fullscreen(),
            "escape" => self.close_camera_viewer(w, cx),
            _ => return false,
        }
        true
    }

    fn finish_camera_seek(&mut self, _: &MouseUpEvent, _: &mut Window, _: &mut Context<Self>) {
        if let Some(v) = &mut self.camera.viewer {
            v.seeking = false;
        }
    }

    pub(super) fn camera_viewer(&self, v: &Viewer, w: &Window, cx: &Context<Self>) -> Div {
        if !v.show {
            return self.single_viewer(v, w, cx);
        }
        let t = Theme::new("", false);
        let entry = &v.files[v.order[v.at]];
        let size = output_size(w);
        if let Some(video) = &v.video {
            video.resize(size.0, size.1);
        }
        let mut page = div()
            .relative()
            .size_full()
            .overflow_hidden()
            .bg(black())
            .text_color(white())
            .flex()
            .items_center()
            .justify_center()
            .on_mouse_up(MouseButton::Left, cx.listener(Self::finish_camera_seek))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::finish_camera_seek))
            .on_mouse_exit(cx.listener(|s, _, _, _| {
                if let Some(v) = &s.camera.viewer {
                    v.over_controls.clear();
                }
            }))
            .on_mouse_move(cx.listener(|s, e: &MouseMoveEvent, w, cx| {
                if let Some(v) = &mut s.camera.viewer {
                    if v.seeking {
                        if e.dragging() {
                            v.seek_at(e.position.x, w);
                            cx.notify();
                        } else {
                            v.seeking = false;
                        }
                    }
                    if !v.visible {
                        cx.notify();
                    }
                    v.reveal();
                }
            }));
        if let Some(frame) = &v.frame {
            // Both frames must use the same viewport, including portrait
            // images whose intrinsic height exceeds the window.
            let image = |frame: &Arc<RenderImage>| {
                img(frame.clone())
                    .absolute()
                    .inset_0()
                    .size_full()
                    .object_fit(ObjectFit::Contain)
            };
            let mut incoming = div().absolute().size_full().top_0().left_0();
            let mut picture = image(frame);
            if let (Some(previous), Some(ready)) = (&v.outgoing, v.ready) {
                let progress = (ready.elapsed().as_secs_f32() / TRANSITION.as_secs_f32()).min(1.);
                if progress < 1. {
                    w.request_animation_frame();
                    if self.camera.prefs.transition == 1 {
                        let (offset, opacity) = slide_layers(progress);
                        page = page.child(image(previous).opacity(opacity));
                        incoming = incoming.left(relative(offset));
                    } else {
                        page = page.child(image(previous));
                        incoming = incoming.child(letterbox(frame.size(0), progress));
                        picture = picture.opacity(progress);
                    }
                }
            }
            page = page.child(incoming.child(picture));
        } else {
            page = page.child(if v.error {
                "Could not open this file."
            } else {
                "Opening…"
            });
        }
        if !w.is_fullscreen() {
            page = page.child(crate::window_controls::titlebar(
                div().absolute().top_0().left_0().w_full().h(px(40.)),
            ));
        }
        v.over_controls.clear();
        if v.cursor_idle && !v.seeking && w.is_window_hovered() && cx.is_cursor_visible() {
            page = page.child(v.over_controls.idle_cursor());
        }
        if !v.visible && !v.paused && !v.error {
            return page;
        }
        let playing = !v.paused;
        let timeline = v.video.is_some() && v.duration > 0;
        if timeline {
            let ratio = (v.position as f32 / v.duration as f32).clamp(0., 1.);
            page = page.child(
                div()
                    .absolute()
                    .bottom(px(76.))
                    .left(px(TRACK_INSET))
                    .right(px(TRACK_INSET))
                    .h(px(22.))
                    .child(v.over_controls.area())
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|s, e: &MouseDownEvent, w, cx| {
                            if let Some(v) = &mut s.camera.viewer {
                                v.seeking = true;
                                v.seek_at(e.position.x, w);
                                cx.notify();
                            }
                        }),
                    )
                    .child(
                        div()
                            .w_full()
                            .h(px(6.))
                            .bg(black().opacity(0.6))
                            .rounded_full()
                            .child(
                                div()
                                    .w(relative(ratio))
                                    .h_full()
                                    .bg(self.theme.accent)
                                    .rounded_full(),
                            ),
                    ),
            );
        }
        let controls = div()
            .absolute()
            .bottom(px(20.))
            .left(px(18.))
            .right(px(18.))
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(6.))
            .rounded(px(16.))
            .bg(black().opacity(0.8))
            .p(px(8.))
            .child(v.over_controls.area())
            .child(
                button("viewer-back", t)
                    .child(icon(0xe72b, 15., white()))
                    .child("Back")
                    .on_click(cx.listener(|s, _, w, cx| s.close_camera_viewer(w, cx))),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .mx(px(6.))
                    .truncate()
                    .child(format!(
                        "{} / {}    {}",
                        v.at + 1,
                        v.order.len(),
                        entry.name
                    )),
            )
            .when(timeline, |d| {
                d.child(div().text_size(px(12.)).mx(px(5.)).child(format!(
                    "{} / {}",
                    crate::player::playback_time(v.position),
                    crate::player::playback_time(v.duration)
                )))
            })
            .child(
                button("viewer-prev", t)
                    .child(icon(0xe892, 16., white()))
                    .on_click(cx.listener(|s, _, w, cx| s.camera_step(-1, w, cx))),
            )
            .child(
                button("viewer-toggle", t)
                    .child(icon(if playing { 0xe769 } else { 0xe768 }, 16., white()))
                    .child(if playing { "Pause" } else { "Play" })
                    .on_click(cx.listener(|s, _, w, cx| s.camera_toggle(w, cx))),
            )
            .child(
                button("viewer-next", t)
                    .child(icon(0xe893, 16., white()))
                    .on_click(cx.listener(|s, _, w, cx| s.camera_step(1, w, cx))),
            )
            .child(
                button("viewer-mute", t)
                    .child(icon(if v.muted { 0xe74f } else { 0xe767 }, 16., white()))
                    .on_click(cx.listener(|s, _, _, cx| s.camera_mute(cx))),
            )
            .child(
                button("viewer-full", t)
                    .child(icon(
                        if w.is_fullscreen() { 0xe73f } else { 0xe740 },
                        16.,
                        white(),
                    ))
                    .on_click(cx.listener(|_, _, w, _| w.toggle_fullscreen())),
            );
        page.child(controls)
    }
}

#[cfg(test)]
mod tests {
    use super::{Arc, Entry, Kind, PathBuf, Preloads, RenderImage, Task};
    use futures_util::FutureExt;

    #[test]
    fn slide_dims_the_old_frame_while_the_new_picture_moves() {
        assert_eq!(super::slide_layers(0.), (1., 1.));
        assert_eq!(super::slide_layers(0.5), (0.125, 0.5));
        assert_eq!(super::slide_layers(1.), (0., 0.));
    }

    #[test]
    fn prepares_three_ahead_in_playback_order_and_reuses_previous_frame() {
        let files = [
            Kind::Photo,
            Kind::Video,
            Kind::Photo,
            Kind::Photo,
            Kind::Photo,
        ]
        .into_iter()
        .enumerate()
        .map(|(i, kind)| Entry {
            match_ms: None,
            path: PathBuf::new(),
            name: String::new(),
            kind,
            modified: 0,
            id: i.to_string(),
        })
        .collect::<Vec<_>>();
        let frame = Some(Arc::new(RenderImage::new([image::Frame::new(
            image::RgbaImage::new(1, 1),
        )])));
        let mut photos = Preloads::default();
        let order = [2, 4, 1, 3, 0];
        let mut started = Vec::new();
        photos.prepare(&files, &order, 0, &frame, |e| {
            started.push(e.id.clone());
            Task::ready(None)
        });
        assert_eq!(started, ["4", "1", "3", "0"]);
        assert!(photos.items.remove("4").is_some());
        photos.prepare(&files, &order, 1, &frame, |_| {
            panic!("adjacent slides should still be cached")
        });
        assert!(photos.items.contains_key("0"));
        let previous = photos
            .items
            .remove("2")
            .unwrap()
            .now_or_never()
            .unwrap()
            .unwrap();
        assert!(Arc::ptr_eq(&previous.frame, frame.as_ref().unwrap()));

        // Reordering or wrapping a short album must not load the same item twice.
        photos.prepare(&files, &[3, 0], 0, &frame, |e| {
            started.push(e.id.clone());
            Task::ready(None)
        });
        assert_eq!(started, ["4", "1", "3", "0"]);
        photos.prepare(&files, &[3], 0, &frame, |_| panic!("only one photo"));
        assert_eq!(photos.items.len(), 1);
    }

    #[test]
    fn slideshow_does_not_reuse_a_decoder_opened_at_a_search_match() {
        let mut files = [Kind::Photo, Kind::Video].map(|kind| Entry {
            id: format!("{kind:?}"),
            name: String::new(),
            kind,
            path: PathBuf::new(),
            modified: 0,
            match_ms: (kind == Kind::Video).then_some(4500),
        });
        let mut cache = Preloads::default();
        let mut started = Vec::new();
        for time in [Some(4500), None, None] {
            files[1].match_ms = time;
            cache.prepare(&files, &[0, 1], 0, &None, |e| {
                started.push(e.match_ms);
                Task::ready(None)
            });
        }
        assert_eq!(started, [Some(4500), None]);
    }

    #[test]
    fn only_the_nearest_video_reserves_a_decoder_and_sliding_replenishes_it() {
        let files = (0..6)
            .map(|i| Entry {
                match_ms: None,
                path: PathBuf::new(),
                name: String::new(),
                kind: if i == 3 { Kind::Photo } else { Kind::Video },
                modified: 0,
                id: i.to_string(),
            })
            .collect::<Vec<_>>();
        let mut cache = Preloads::default();
        let order = [0, 1, 2, 3, 4, 5];
        let mut started = vec![];
        for at in 0..2 {
            cache.prepare(&files, &order, at, &None, |e| {
                started.push(e.id.clone());
                Task::ready(None)
            });
            assert_eq!(cache.items.len(), 2);
        }
        assert_eq!(started, ["1", "3", "2"]);
        assert!(!cache.items.contains_key("1"));
    }
}
