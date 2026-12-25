//! Device selection and local tests use CPAL device names, as does Rooms.
//! The test never sends audio over the network or writes it to disk.
use super::*;
use crate::rooms::voice::{self, Capture, Echo, FRAME, Frame, Framer, Processing, RATE, Transmit};
use cpal::{
    Device, FromSample, SampleFormat, SizedSample, Stream, StreamConfig,
    traits::{DeviceTrait, HostTrait, StreamTrait},
};
use std::{
    cell::Cell,
    rc::Rc,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU32, Ordering},
    },
    time::Instant,
};

const PROCESSING: [(&str, &str); 3] = [
    ("blackpearl", "Remove echo and noise"),
    ("light", "Lighter processing, for slower computers"),
    ("off", "Off: send the microphone as it is"),
];

#[derive(Default)]
pub(super) struct Voice {
    inputs: Vec<String>,
    outputs: Vec<String>,
    message: String,
    test: Option<Arc<Test>>,
    timer: Option<Task<()>>,
    dragging: bool,
    draft: Option<i32>,
}

#[derive(Default)]
struct Test {
    peak: AtomicU32,
    cancelled: AtomicBool,
    finish: AtomicBool,
    recording: AtomicBool,
    failed: Arc<AtomicBool>,
    speech: AtomicBool,
    elapsed: AtomicU32,
    sent: AtomicU32,
    completed: Mutex<Option<Result<()>>>,
}
impl Test {
    fn status(&self, ptt: bool) -> String {
        let frames = self.elapsed.load(Ordering::Relaxed);
        if self.recording.load(Ordering::Acquire) {
            let hint = if ptt {
                " Push to talk is on, so this records as if you held V."
            } else {
                ""
            };
            format!(
                "Recording, {} of 10 s. Talk, drop something or type, then press Stop and play back.{hint}",
                frames / 50
            )
        } else if frames > 0 {
            format!(
                "Playing back what others would hear. {:.1} of {:.1} s was sent.",
                self.sent.load(Ordering::Relaxed) as f32 / 50.,
                frames as f32 / 50.
            )
        } else {
            "Playing test sound…".into()
        }
    }
}
impl Voice {
    pub(super) fn stop(&mut self) {
        if let Some(test) = self.test.take() {
            test.cancelled.store(true, Ordering::Release);
        }
        self.timer = None;
        self.dragging = false;
        self.draft = None;
        self.message.clear();
    }
}
impl Drop for Voice {
    fn drop(&mut self) {
        self.stop();
    }
}
fn devices() -> Result<(Vec<String>, Vec<String>)> {
    let host = cpal::default_host();
    let names = |devices: Vec<Device>| {
        let mut names: Vec<_> = devices.into_iter().filter_map(|d| d.name().ok()).collect();
        names.sort();
        names.dedup();
        names.insert(0, String::new());
        names
    };
    Ok((
        names(host.input_devices()?.collect()),
        names(host.output_devices()?.collect()),
    ))
}
// The microphone callback only frames samples. Echo suppression, detection,
// Opus and replay decoding run on the test worker, as in a joined room.
#[derive(Default)]
struct Recording {
    samples: Vec<f32>,
    sent: usize,
}

impl Recording {
    fn push(
        &mut self,
        frame: Frame,
        settings: Transmit,
        capture: &mut Capture,
        decoder: &mut opus::Decoder,
        state: &Test,
    ) -> Result<()> {
        self.samples.resize(self.samples.len() + FRAME, 0.);
        let mut decoded = Vec::new();
        let mut failed = false;
        let (speech, level) = capture.frame(frame, settings, |packet| {
            let mut audio = [0.; FRAME];
            match decoder.decode_float(&packet[5..], &mut audio, false) {
                Ok(FRAME) => decoded.extend_from_slice(&audio),
                _ => failed = true,
            }
        });
        ensure!(!failed, "Could not decode the microphone test.");
        // The gate can open with a burst containing earlier frames. Place
        // these back in their original positions instead of extending time.
        let start = self.samples.len().saturating_sub(decoded.len());
        self.samples[start..].copy_from_slice(&decoded);
        self.sent += decoded.len() / FRAME;
        state.peak.fetch_max(level.to_bits(), Ordering::Relaxed);
        state.speech.store(speech, Ordering::Relaxed);
        state
            .elapsed
            .store((self.samples.len() / FRAME) as u32, Ordering::Relaxed);
        state.sent.store(self.sent as u32, Ordering::Relaxed);
        Ok(())
    }
}

fn record(name: &str, out: &Device, settings: Transmit, state: &Arc<Test>) -> Result<Vec<f32>> {
    let mic = voice::device(name, true)?;
    let (reference, mut echo) = Echo::new();
    #[cfg(windows)]
    let _loopback = (settings.mode != Processing::Off)
        .then(|| voice::loopback(out, reference).ok())
        .flatten();
    #[cfg(not(windows))]
    let _ = (reference, out);
    let mut capture = Capture::new()?;
    let mut decoder = opus::Decoder::new(RATE, opus::Channels::Mono)?;
    let mut recording = Recording::default();
    let mut framer = Framer::default();
    let (tx, rx) = std::sync::mpsc::sync_channel::<Frame>(32);
    let stream = voice::input_stream(
        &mic,
        &mic.default_input_config()?,
        Box::new(move |x, rate| {
            framer.push(x, rate, |frame| {
                let _ = tx.try_send(*frame);
            });
        }),
        state.failed.clone(),
    )?;
    stream.play()?;
    let start = Instant::now();
    while recording.samples.len() < RATE as usize * 10 && !state.finish.load(Ordering::Acquire) {
        if state.cancelled.load(Ordering::Acquire) {
            return Ok(Vec::new());
        }
        ensure!(
            !state.failed.load(Ordering::Acquire),
            "The microphone disconnected."
        );
        ensure!(
            start.elapsed() < Duration::from_secs(12),
            "The microphone stopped responding."
        );
        match rx.recv_timeout(Duration::from_millis(30)) {
            Ok(mut frame) => {
                capture.process_echo(&mut echo, &mut frame, settings.mode);
                recording.push(frame, settings, &mut capture, &mut decoder, state)?;
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
            Err(_) => anyhow::bail!("The microphone disconnected."),
        }
    }
    drop(stream);
    state.recording.store(false, Ordering::Release);
    ensure!(
        !recording.samples.is_empty(),
        "No samples received from the microphone."
    );
    ensure!(
        recording.sent > 0,
        "Nothing would have been sent. BlackPearl didn't hear any speech."
    );
    Ok(recording.samples)
}
fn output<T: SizedSample + FromSample<f32>>(
    out: &Device,
    cfg: &StreamConfig,
    state: Arc<Test>,
    samples: Vec<f32>,
    rate: u32,
    volume: f32,
) -> Result<Stream> {
    let channels = cfg.channels as usize;
    ensure!(
        channels > 0 && cfg.sample_rate.0 > 0,
        "Invalid output configuration."
    );
    let ratio = rate as f64 / cfg.sample_rate.0 as f64;
    let mut pos = 0f64;
    let error = state.clone();
    Ok(out.build_output_stream(
        cfg,
        move |buffer: &mut [T], _| {
            for frame in buffer.chunks_exact_mut(channels) {
                let value = samples.get(pos as usize).copied().unwrap_or(0.);
                frame.fill(T::from_sample((value * volume).clamp(-1., 1.)));
                pos += ratio;
            }
            if pos as usize >= samples.len() {
                state.finish.store(true, Ordering::Release);
            }
        },
        move |_| error.failed.store(true, Ordering::Release),
        None,
    )?)
}
fn wait(state: &Test, timeout: Duration) -> Result<()> {
    let start = Instant::now();
    while !state.finish.load(Ordering::Acquire) && !state.cancelled.load(Ordering::Acquire) {
        ensure!(
            !state.failed.load(Ordering::Acquire),
            "The audio device disconnected."
        );
        ensure!(
            start.elapsed() < timeout,
            "The audio device stopped responding."
        );
        std::thread::sleep(Duration::from_millis(15));
    }
    Ok(())
}
fn run_test(
    mic: Option<String>,
    out: String,
    volume: f32,
    settings: Transmit,
    state: &Arc<Test>,
) -> Result<()> {
    if state.cancelled.load(Ordering::Acquire) {
        return Ok(());
    }
    let out = voice::device(&out, false)?;
    let samples = if let Some(name) = mic {
        record(&name, &out, settings, state)?
    } else {
        voice::chime(&[660., 880.])
    };
    let rate = RATE;
    if state.cancelled.load(Ordering::Acquire) {
        return Ok(());
    }
    state.finish.store(false, Ordering::Release);
    let cfg = out.default_output_config()?;
    let stream = match cfg.sample_format() {
        SampleFormat::F32 => output::<f32>,
        SampleFormat::I16 => output::<i16>,
        SampleFormat::U16 => output::<u16>,
        SampleFormat::I32 => output::<i32>,
        _ => anyhow::bail!("Unsupported speaker format."),
    }(&out, &cfg.config(), state.clone(), samples, rate, volume)?;
    stream.play()?;
    wait(state, Duration::from_secs(13))?;
    std::thread::sleep(Duration::from_millis(120)); // Let the output driver drain its last buffer.
    Ok(())
}
fn display(name: &str) -> String {
    if name.is_empty() {
        if cfg!(windows) {
            "Windows default"
        } else {
            "System default"
        }
        .to_owned()
    } else {
        name.to_owned()
    }
}
fn volume_at(x: Pixels, track: Bounds<Pixels>) -> i32 {
    let fraction = (x - track.left()) / track.size.width.max(px(1.));
    (fraction.clamp(0., 1.) * 40.).round() as i32 * 5
}
impl Settings {
    pub(super) fn show_voice(&mut self, cx: &mut Context<Self>) {
        let list = cx.background_executor().spawn(async { devices() });
        cx.spawn(async move |view, cx| {
            let result = list.await;
            let _ = view.update(cx, |s, cx| {
                match result {
                    Ok((inputs, outputs)) => {
                        s.voice.inputs = inputs;
                        s.voice.outputs = outputs;
                    }
                    Err(e) => s.voice.message = e.to_string(),
                }
                cx.notify();
            });
        })
        .detach();
    }
    fn start_test(&mut self, record: bool, cx: &mut Context<Self>) {
        if let Some(test) = &self.voice.test {
            if test.recording.load(Ordering::Acquire) {
                test.finish.store(true, Ordering::Release);
            } else {
                self.voice.stop();
                cx.notify();
            }
            return;
        }
        let mic = record.then(|| self.values["voiceInput"].clone());
        let output = self.values["voiceOutput"].clone();
        let state = Arc::new(Test::default());
        state.recording.store(record, Ordering::Release);
        let worker = state.clone();
        let settings = Transmit {
            mode: Processing::from_setting(&self.values["voiceProcessing"]),
            always: self.values["voiceAlwaysOn"] == "true",
            ptt: self.values["voicePushToTalk"] == "true",
            held: true,
            muted: false,
        };
        let volume = self.volume() as f32 / 100.;
        std::thread::spawn(move || {
            let result = run_test(mic, output, volume, settings, &worker);
            *worker.completed.lock().unwrap() = Some(result);
        });
        self.voice.test = Some(state.clone());
        cx.notify();
        self.voice.timer = Some(cx.spawn(async move |view, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(50))
                    .await;
                let finished = state.completed.lock().unwrap().take();
                let done = finished.is_some();
                if view
                    .update(cx, |s, cx| {
                        if let Some(result) = finished {
                            s.voice.message = match result {
                                Ok(()) => "Test finished.".into(),
                                Err(e) => e.to_string(),
                            };
                            s.voice.test = None;
                        }
                        cx.notify();
                    })
                    .is_err()
                    || done
                {
                    break;
                }
            }
        }));
    }
    fn volume(&self) -> i32 {
        self.voice.draft.unwrap_or_else(|| {
            self.values["voiceVolume"]
                .parse::<i32>()
                .unwrap_or(100)
                .clamp(0, 200)
        })
    }
    fn save_volume(&mut self, cx: &mut Context<Self>) {
        self.voice.dragging = false;
        if let Some(value) = self.voice.draft.take()
            && let Err(e) = self.save("voiceVolume", value, cx)
        {
            self.message(e, cx);
        }
        cx.notify();
    }
    fn slider(&self, cx: &Context<Self>) -> Div {
        let t = self.theme;
        let value = self.volume();
        let width = relative(value as f32 / 200.);
        let bounds = Rc::new(Cell::new(Bounds::default()));
        let down = bounds.clone();
        let drag = bounds.clone();
        let slider = row()
            .id("voice-volume")
            .tab_index(0)
            .flex_1()
            .h(px(32.))
            .px(px(10.))
            .border_1()
            .border_color(transparent_black())
            .rounded_full()
            .focus_visible(|d| d.border_color(t.accent))
            .cursor_pointer()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |s, ev: &MouseDownEvent, _, cx| {
                    s.voice.dragging = true;
                    s.voice.draft = Some(volume_at(ev.position.x, down.get()));
                    cx.notify();
                }),
            )
            .on_mouse_move(cx.listener(move |s, ev: &MouseMoveEvent, _, cx| {
                if ev.dragging() && s.voice.dragging {
                    s.voice.draft = Some(volume_at(ev.position.x, drag.get()));
                    cx.notify();
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|s, _, _, cx| s.save_volume(cx)),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|s, _, _, cx| {
                    if s.voice.dragging {
                        s.save_volume(cx);
                    }
                }),
            )
            .on_key_down(cx.listener(|s, ev: &KeyDownEvent, _, cx| {
                let value = match ev.keystroke.key.as_str() {
                    "left" | "down" => s.volume() - 5,
                    "right" | "up" => s.volume() + 5,
                    "pageup" => s.volume() + 10,
                    "pagedown" => s.volume() - 10,
                    "home" => 0,
                    "end" => 200,
                    _ => return,
                };
                s.voice.draft = Some(value.clamp(0, 200));
                s.save_volume(cx);
                cx.stop_propagation();
            }))
            .child(
                row()
                    .w_full()
                    .h(px(6.))
                    .relative()
                    .rounded_full()
                    .bg(t.well)
                    .child(div().w(width).h_full().rounded_full().bg(t.accent))
                    .child(
                        div()
                            .absolute()
                            .left(width)
                            .ml(px(-9.))
                            .size(px(18.))
                            .rounded_full()
                            .bg(t.accent)
                            .shadow_sm(),
                    ),
            );
        row()
            .max_w(px(460.))
            .child(
                div()
                    .flex_1()
                    .on_children_prepainted(move |children, _, _| {
                        if let Some(b) = children.first() {
                            bounds.set(Bounds::new(
                                point(b.left() + px(11.), b.top()),
                                size(b.size.width - px(22.), b.size.height),
                            ));
                        }
                    })
                    .child(slider),
            )
            .child(label_text(format!("{value}%")).text_right().w(px(56.)))
    }
    fn device_picker(&self, mic: bool, cx: &Context<Self>) -> Div {
        let key = if mic { "voiceInput" } else { "voiceOutput" };
        let selected = &self.values[key];
        let options = if mic {
            &self.voice.inputs
        } else {
            &self.voice.outputs
        };
        let label = if !options.is_empty() && !options.contains(selected) {
            format!("{selected} (not connected)")
        } else {
            display(selected)
        };
        self.picker(
            key,
            460.,
            label,
            !options.is_empty(),
            cx,
            move |s| {
                let choices = if mic {
                    &s.voice.inputs
                } else {
                    &s.voice.outputs
                };
                choices.iter().map(|d| display(d)).collect()
            },
            move |s, i, cx| {
                let choices = if mic {
                    &s.voice.inputs
                } else {
                    &s.voice.outputs
                };
                let device = choices
                    .get(i)
                    .cloned()
                    .ok_or_else(|| anyhow!("The device list changed. Select the device again."))?;
                s.voice.stop();
                s.save(key, device, cx)
            },
        )
    }
    pub(super) fn voice_page(&self, cx: &Context<Self>) -> Div {
        let t = self.theme;
        let running = self.voice.test.is_some();
        let recording = self
            .voice
            .test
            .as_ref()
            .is_some_and(|test| test.recording.load(Ordering::Acquire));
        let level = self
            .voice
            .test
            .as_ref()
            .filter(|_| recording)
            .map(|test| f32::from_bits(test.peak.swap(0, Ordering::Relaxed)).clamp(0., 1.))
            .unwrap_or(0.);
        let status = self
            .voice
            .test
            .as_deref()
            .map(|test| test.status(self.values["voicePushToTalk"] == "true"))
            .unwrap_or_else(|| self.voice.message.clone());
        let speech = self
            .voice
            .test
            .as_ref()
            .is_some_and(|test| test.speech.load(Ordering::Relaxed));
        let devices=self.card().child(title("Devices"))
            .child(self.hint("Talk with everyone in your room while you watch. Device and volume changes apply while you are in voice chat."))
            .child(label_text("Microphone").mt(px(14.)).mb(px(6.))).child(self.device_picker(true,cx))
            .child(row().max_w(px(460.)).gap(px(10.)).my(px(10.)).child(icon(0xe720,12.,t.muted))
                .child(div().flex_1().h(px(6.)).rounded_full().bg(t.well).child(div().w(relative(level)).h_full().rounded_full().bg(if speech {rgb(0x3fb97a).into()}else{t.muted}))))
            .when(!status.is_empty(),|d|d.child(self.hint(status.to_owned()).mb(px(6.))))
            .child(row().child(self.button("record",if recording{"Stop and play back"}else if running{"Stop playback"}else{"Record a test"},true,cx,|s,_,cx|{s.start_test(true,cx);Ok(())})))
            .child(self.hint("Talk, drop something or type, then listen. You hear what others in the room would hear with these settings, for up to 10 seconds.").mt(px(6.)))
            .child(label_text("Speakers or headphones").mt(px(14.)).mb(px(6.)))
            .child(row().flex_wrap().gap(px(8.)).child(self.device_picker(false,cx)).child(self.button("sound","Play test sound",!running,cx,|s,_,cx|{s.start_test(false,cx);Ok(())})))
            .child(self.hint("The system default follows the device you choose in sound settings. A Bluetooth headset's own microphone can switch the headset to call-quality sound, movie included. A separate microphone keeps full quality.").mt(px(6.)));
        let processing = PROCESSING
            .iter()
            .find(|(k, _)| {
                Processing::from_setting(k)
                    == Processing::from_setting(&self.values["voiceProcessing"])
            })
            .unwrap_or(&PROCESSING[0])
            .1;
        let talking=self.card().child(title("Talking")).child(label_text("Microphone processing").my(px(6.)))
            .child(self.picker("processing",460.,processing,true,cx,|_|PROCESSING.iter().map(|p|p.1.to_owned()).collect(),|s,i,cx|{
                s.save("voiceProcessing",PROCESSING[i].0,cx)?;s.save("voiceEcho",i!=2,cx)
            }))
            .child(self.hint("BlackPearl reduces echo and background noise and evens out your level. The bar turns green when BlackPearl detects speech during a test. Lighter processing uses less of the processor.").mt(px(6.)))
            .child(self.toggle("voicePushToTalk","Push to talk · hold V to speak",true,cx).mt(px(14.)))
            .child(self.hint("Otherwise BlackPearl sends your voice when you speak, and V mutes or unmutes you. Keys work while BlackPearl is the active window."))
            .child(self.toggle("voiceAlwaysOn","Send my microphone continuously",true,cx).mt(px(14.)))
            .child(self.hint("Nothing is held back waiting for speech to be detected. Uses a little more bandwidth."))
            .child(self.toggle("voiceAutoJoin","Join voice automatically when I enter a room",true,cx).mt(px(14.)))
            ;
        let listening = self
            .card()
            .child(title("Listening"))
            .child(label_text("Voice volume").mt(px(8.)))
            .child(self.slider(cx))
            .child(
                self.toggle(
                    "voiceDucking",
                    "Lower the video while people talk",
                    true,
                    cx,
                )
                .mt(px(14.)),
            )
            .child(self.hint("The movie fades to half volume while someone speaks, then returns."));
        col().child(devices).child(talking).child(listening)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn slider_snaps_and_clamps() {
        let b = Bounds::new(point(px(10.), px(20.)), size(px(400.), px(6.)));
        for (x, v) in [(0., 0), (215., 105), (310., 150), (450., 200)] {
            assert_eq!(volume_at(px(x), b), v);
        }
    }

    #[test]
    fn trial_records_gate_timing_and_push_to_talk_through_opus() -> Result<()> {
        let state = Test::default();
        state.recording.store(true, Ordering::Relaxed);
        let mut recording = Recording::default();
        let mut input = Capture::new()?;
        let mut decoder = opus::Decoder::new(RATE, opus::Channels::Mono)?;
        // The packaged speech detector rejects a steady sine wave. Use
        // the same synthetic syllables as a room call, with either detector.
        let speech = voice::synthetic_voice();
        for _ in 0..50 {
            recording.push(
                [0.; FRAME],
                Transmit::default(),
                &mut input,
                &mut decoder,
                &state,
            )?;
        }
        assert_eq!(recording.sent, 0);
        assert!(state.status(true).contains("1 of 10"));
        assert!(state.status(true).contains("held V"));
        for &frame in &speech {
            recording.push(frame, Transmit::default(), &mut input, &mut decoder, &state)?;
        }
        let elapsed = 50 + speech.len();
        assert!(
            recording.sent > speech.len() && recording.sent < elapsed,
            "expected speech and pre-roll, received {} of {elapsed} frames",
            recording.sent
        );
        assert_eq!(recording.samples.len(), elapsed * FRAME);
        assert!(recording.samples[..25 * FRAME].iter().all(|&x| x == 0.));
        assert!(
            recording.samples[50 * FRAME..]
                .iter()
                .any(|&x| x.abs() > 0.01)
        );
        state.recording.store(false, Ordering::Release);
        assert!(state.status(false).contains("Playing back"));
        let mut held = Recording::default();
        held.push(
            [0.; FRAME],
            Transmit {
                ptt: true,
                held: true,
                ..Default::default()
            },
            &mut Capture::new()?,
            &mut decoder,
            &state,
        )?;
        assert_eq!(held.sent, 1);
        Ok(())
    }

    #[test]
    fn disconnected_unresponsive_and_cancelled_tests_finish_without_devices() {
        let state = Arc::new(Test::default());
        assert!(
            wait(&state, Duration::ZERO)
                .unwrap_err()
                .to_string()
                .contains("responding")
        );
        state.failed.store(true, Ordering::Relaxed);
        assert!(
            wait(&state, Duration::ZERO)
                .unwrap_err()
                .to_string()
                .contains("disconnected")
        );
        let mut voice = Voice::default();
        voice.test = Some(state.clone());
        voice.dragging = true;
        voice.draft = Some(50);
        voice.stop();
        assert!(state.cancelled.load(Ordering::Acquire));
        assert!(voice.test.is_none() && !voice.dragging && voice.draft.is_none());
        assert!(wait(&state, Duration::ZERO).is_ok());
    }
}
