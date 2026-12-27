//! Voice-v1 uses mono Opus, 20 ms per packet. Audio devices live only for a
//! joined voice session, or an explicit local microphone test in Settings.
mod capture;
mod control;
mod echo;
mod fourier;
mod guard;
mod mix;
mod native;
mod processing;
pub(crate) use capture::{Capture, Framer};
pub(super) use control::Control;
pub(crate) use echo::Echo;
pub(crate) use mix::chime;
pub(crate) use processing::Processing;

use anyhow::{Result, anyhow, bail};
use cpal::{
    FromSample, SampleFormat, SizedSample, Stream, StreamConfig,
    traits::{DeviceTrait, HostTrait, StreamTrait},
};
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU16, AtomicU32, AtomicU64, Ordering},
        mpsc::{SyncSender, sync_channel},
    },
    time::Instant,
};
use tokio::sync::mpsc;

pub(crate) const RATE: u32 = 48000;
pub(crate) const FRAME: usize = 960;
pub(crate) type Frame = [f32; FRAME];
const BLOCK: usize = FRAME / 2;
type Block = [f32; BLOCK];
const END: u8 = 1;
const SILENT: u8 = 2;
const LISTEN_ONLY: &str =
    "Listening only. Check your microphone and permissions in voice settings, then rejoin voice.";

#[derive(Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Transmit {
    pub mode: Processing,
    pub muted: bool,
    pub ptt: bool,
    pub held: bool,
    pub always: bool,
}
impl Transmit {
    fn enabled(self) -> bool {
        !self.muted && (!self.ptt || self.held)
    }
    fn bits(self) -> u32 {
        u32::from(self.muted)
            | (u32::from(self.ptt) << 1)
            | (u32::from(self.held) << 2)
            | (u32::from(self.always) << 3)
            | ((self.mode as u32) << 4)
    }
    fn read(value: u32) -> Self {
        Self {
            muted: value & 1 != 0,
            ptt: value & 2 != 0,
            held: value & 4 != 0,
            always: value & 8 != 0,
            mode: match (value >> 4) & 3 {
                1 => Processing::Light,
                2 => Processing::Off,
                _ => Processing::Standard,
            },
        }
    }
}

struct Shared {
    state: AtomicU32,
    no_input: AtomicBool,
    failed: Arc<AtomicBool>,
    mix: Mutex<mix::Mix>,
    calibration: Mutex<processing::Calibration>,
    echo_found: Mutex<Option<bool>>,
    volume: AtomicU16,
    gains: [AtomicU16; 256],
    epoch: Instant,
    spoken: [AtomicU64; 256],
    local_spoken: AtomicU64,
    peak: AtomicU16,
}
impl Default for Shared {
    fn default() -> Self {
        Self {
            state: Default::default(),
            no_input: Default::default(),
            failed: Default::default(),
            mix: Default::default(),
            calibration: Default::default(),
            echo_found: Default::default(),
            volume: AtomicU16::new(100),
            gains: std::array::from_fn(|_| AtomicU16::new(100)),
            epoch: Instant::now(),
            spoken: std::array::from_fn(|_| AtomicU64::new(0)),
            local_spoken: Default::default(),
            peak: Default::default(),
        }
    }
}
impl Shared {
    fn gain(&self, slot: u8) -> f32 {
        self.gains[slot as usize].load(Ordering::Relaxed) as f32 / 100.
    }
    fn now(&self) -> u64 {
        self.epoch.elapsed().as_millis() as u64 + 1
    }
    fn transmit(&self) -> Transmit {
        Transmit::read(self.state.load(Ordering::Acquire))
    }
    // A generation accompanies every input frame. Even a quick mute/unmute
    // invalidates any queued samples, partial frame and unsent pre-roll.
    fn update(&self, apply: impl Fn(&mut Transmit)) {
        let _ = self
            .state
            .try_update(Ordering::AcqRel, Ordering::Acquire, |old| {
                let mut s = Transmit::read(old);
                apply(&mut s);
                (s.bits() != old & 0xff).then(|| (old.wrapping_add(256) & !255) | s.bits())
            });
    }
}
pub(super) struct Devices {
    input: String,
    output: String,
    calibration: String,
    shared: Arc<Shared>,
}
pub(super) struct Audio {
    _input: Option<Stream>,
    _output: Stream,
    _loopback: Option<Stream>,
    shared: Arc<Shared>,
}

pub(crate) fn device(name: &str, mic: bool) -> Result<cpal::Device> {
    let host = cpal::default_host();
    let selected = match (name.is_empty(), mic) {
        (true, true) => host.default_input_device(),
        (true, false) => host.default_output_device(),
        (false, true) => host
            .input_devices()?
            .find(|d| d.name().ok().as_deref() == Some(name)),
        (false, false) => host
            .output_devices()?
            .find(|d| d.name().ok().as_deref() == Some(name)),
    };
    selected.ok_or_else(|| {
        anyhow!(if mic {
            "No microphone available. Check your voice settings."
        } else {
            "No voice output available. Check your voice settings."
        })
    })
}

type Consumer = Box<dyn FnMut(f32, u32) + Send>;
fn input<T: SizedSample>(
    device: &cpal::Device,
    config: &StreamConfig,
    mut accept: Consumer,
    failed: Arc<AtomicBool>,
) -> Result<Stream>
where
    f32: FromSample<T>,
{
    let rate = config.sample_rate.0;
    let channels = config.channels as usize;
    anyhow::ensure!(
        rate > 0 && channels > 0,
        "Invalid microphone configuration."
    );
    Ok(device.build_input_stream(
        config,
        move |samples: &[T], _| {
            for frame in samples.chunks_exact(channels) {
                accept(
                    frame.iter().map(|s| s.to_sample::<f32>()).sum::<f32>() / channels as f32,
                    rate,
                );
            }
        },
        move |_| failed.store(true, Ordering::Release),
        None,
    )?)
}

pub(crate) fn input_stream(
    device: &cpal::Device,
    config: &cpal::SupportedStreamConfig,
    accept: Consumer,
    failed: Arc<AtomicBool>,
) -> Result<Stream> {
    (match config.sample_format() {
        SampleFormat::F32 => input::<f32>,
        SampleFormat::I16 => input::<i16>,
        SampleFormat::U16 => input::<u16>,
        SampleFormat::I32 => input::<i32>,
        _ => bail!("Unsupported microphone format."),
    })(device, &config.config(), accept, failed)
}

fn output<T: SizedSample + FromSample<f32>>(
    device: &cpal::Device,
    config: &StreamConfig,
    shared: Arc<Shared>,
    reference: Option<SyncSender<Frame>>,
) -> Result<Stream> {
    let channels = config.channels as usize;
    let rate = config.sample_rate.0;
    anyhow::ensure!(
        rate > 0 && channels > 0,
        "Invalid voice output configuration."
    );
    let failed = shared.failed.clone();
    let mut framer = Framer::default();
    Ok(device.build_output_stream(
        config,
        move |samples: &mut [T], _| {
            if let Ok(mut mix) = shared.mix.try_lock() {
                for frame in samples.chunks_exact_mut(channels) {
                    let x = mix.pull(rate, &shared);
                    frame.fill(T::from_sample(x));
                    if let Some(tx) = &reference {
                        framer.push(x, rate, |frame| {
                            let _ = tx.try_send(*frame);
                        });
                    }
                }
            } else {
                samples.fill(T::EQUILIBRIUM);
            }
        },
        move |_| failed.store(true, Ordering::Release),
        None,
    )?)
}

// On Windows CPAL opens a render endpoint for input in WASAPI loopback mode.
// This includes the movie when the movie and voice share the endpoint. On
// other platforms (and if loopback fails) use our own rendered voice mix.
#[cfg(windows)]
pub(crate) fn loopback(device: &cpal::Device, reference: SyncSender<Frame>) -> Result<Stream> {
    let mut framer = Framer::default();
    let stream = input_stream(
        device,
        &device.default_output_config()?,
        Box::new(move |x, rate| {
            framer.push(x, rate, |frame| {
                let _ = reference.try_send(*frame);
            });
        }),
        Default::default(),
    )?;
    stream.play()?;
    Ok(stream)
}

fn microphone(
    name: &str,
    calibration: &str,
    shared: Arc<Shared>,
    tx: mpsc::Sender<Vec<u8>>,
    mut echo: echo::Echo,
) -> Result<Stream> {
    let mic = device(name, true)?;
    let mut capture = Capture::new()?;
    let level = processing::Calibration::load(mic.name().unwrap_or_default(), calibration);
    capture.processor.restore(&level);
    let mut remembered = *shared.echo_found.lock().unwrap();
    echo.remembered = remembered;
    *shared.calibration.lock().unwrap() = level;
    let (send, receive) = sync_channel::<(u32, Frame)>(16);
    let mut framer = Framer::default();
    let mut previous = shared.state.load(Ordering::Acquire);
    let input = shared.clone();
    let stream = input_stream(
        &mic,
        &mic.default_input_config()?,
        Box::new(move |x, rate| {
            let generation = input.state.load(Ordering::Acquire);
            if previous != generation {
                framer = Framer::default();
                previous = generation;
            }
            let x = if Transmit::read(generation).enabled() {
                x
            } else {
                0.
            };
            framer.push(x, rate, |frame| {
                let _ = send.try_send((generation, *frame));
            });
        }),
        shared.failed.clone(),
    )?;
    // The device callback never waits for DSP, Opus or a network sender.
    std::thread::Builder::new()
        .name("Voice processing".into())
        .spawn(move || {
            let mut last = None;
            while let Ok((generation, mut frame)) = receive.recv() {
                if generation != shared.state.load(Ordering::Acquire) {
                    continue;
                }
                if last != Some(generation) {
                    if last.is_some() {
                        echo.reset();
                    }
                    capture.reset(|packet| {
                        let _ = tx.try_send(packet.to_vec());
                    });
                    last = Some(generation);
                }
                let state = Transmit::read(generation);
                if !state.enabled() {
                    capture.process_echo(&mut echo, &mut frame, Processing::Off);
                    continue;
                }
                capture.process_echo(&mut echo, &mut frame, state.mode);
                if echo.remembered != remembered {
                    remembered = echo.remembered;
                    *shared.echo_found.lock().unwrap() = remembered;
                }
                let (speech, level) = capture.frame(frame, state, |packet| {
                    if generation == shared.state.load(Ordering::Acquire) {
                        let _ = tx.try_send(packet.to_vec());
                    }
                });
                shared
                    .peak
                    .fetch_max((level * 100.).round() as u16, Ordering::Relaxed);
                if let Some(learned) = capture.processor.learned() {
                    shared.calibration.lock().unwrap().learned = Some(learned);
                }
                if speech || state.ptt {
                    shared.local_spoken.store(shared.now(), Ordering::Relaxed);
                }
            }
        })?;
    stream.play()?;
    Ok(stream)
}

impl Audio {
    pub fn open(devices: Devices, tx: mpsc::Sender<Vec<u8>>) -> Result<Self> {
        let shared = devices.shared;
        let speakers = device(&devices.output, false)?;
        let sink = speakers.default_output_config()?;
        let (reference, echo) = echo::Echo::new();
        #[cfg(windows)]
        let loopback = (shared.transmit().mode != Processing::Off)
            .then(|| loopback(&speakers, reference.clone()).ok())
            .flatten();
        #[cfg(not(windows))]
        let loopback: Option<Stream> = None;
        let output = match sink.sample_format() {
            SampleFormat::F32 => output::<f32>,
            SampleFormat::I16 => output::<i16>,
            SampleFormat::U16 => output::<u16>,
            SampleFormat::I32 => output::<i32>,
            _ => bail!("Unsupported voice output format."),
        }(
            &speakers,
            &sink.config(),
            shared.clone(),
            loopback.is_none().then_some(reference),
        )?;
        output.play()?;
        let input = microphone(
            &devices.input,
            &devices.calibration,
            shared.clone(),
            tx,
            echo,
        )
        .ok();
        if input.is_none() {
            shared.no_input.store(true, Ordering::Release);
            shared.update(|s| s.muted = true);
        }
        shared.mix.lock().unwrap().cue(true);
        Ok(Self {
            _input: input,
            _output: output,
            _loopback: loopback,
            shared,
        })
    }
    pub fn microphone_problem(&self) -> Option<&'static str> {
        self.shared
            .no_input
            .load(Ordering::Acquire)
            .then_some(LISTEN_ONLY)
    }
    pub fn muted(&self) -> bool {
        self.shared.transmit().muted
    }
    pub fn mute(&self, value: bool) {
        self.shared.update(|s| {
            s.muted = value;
            if value {
                s.held = false;
            }
        });
    }
    pub fn failed(&self) -> bool {
        self.shared.failed.load(Ordering::Acquire)
    }
    pub fn receive(&self, slot: u8, bytes: &[u8]) {
        self.shared
            .mix
            .lock()
            .unwrap()
            .receive(slot, bytes, &self.shared);
    }
}
impl Drop for Audio {
    fn drop(&mut self) {
        self.mute(true);
    }
}

#[cfg(test)]
mod tests;
#[cfg(test)]
pub(crate) use tests::synthetic_voice;
