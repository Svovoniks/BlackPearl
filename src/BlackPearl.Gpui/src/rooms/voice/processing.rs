//! Frame analysis and gain control for both the microphone test and room voice.
//! Gain and model processing use 10 ms blocks. The portable pitch detector
//! and Opus encoder use 20 ms frames.
mod silero;
use super::{BLOCK, Block, FRAME, Frame, RATE};

#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub(crate) enum Processing {
    #[default]
    Standard,
    Light,
    Off,
}
impl Processing {
    pub(crate) fn from_setting(value: &str) -> Self {
        match value {
            "light" => Self::Light,
            "off" | "raw" => Self::Off,
            _ => Self::Standard,
        }
    }
}

pub(super) fn power(x: &[f32]) -> f32 {
    x.iter().map(|s| s * s).sum::<f32>() / x.len() as f32
}

fn db(power: f32) -> f32 {
    10. * (power + 1e-10).log10()
}

// Second-order Butterworth, transposed direct form II. The voice band filters
// are used only by the detector, including in unprocessed mode.
pub(super) struct Filter {
    b: f32,
    middle: f32,
    a1: f32,
    a2: f32,
    z1: f32,
    z2: f32,
}
impl Filter {
    pub(super) fn new(hz: f32, high_pass: bool) -> Self {
        let w = std::f32::consts::TAU * hz / RATE as f32;
        let alpha = w.sin() * std::f32::consts::FRAC_1_SQRT_2;
        let sign = if high_pass { -1. } else { 1. };
        let b = (1. - sign * w.cos()) / (2. * (1. + alpha));
        Self {
            b,
            middle: sign * 2. * b,
            a1: -2. * w.cos() / (1. + alpha),
            a2: (1. - alpha) / (1. + alpha),
            z1: 0.,
            z2: 0.,
        }
    }
    pub(super) fn run(&mut self, x: f32) -> f32 {
        let y = self.b * x + self.z1;
        self.z1 = self.middle * x - self.a1 * y + self.z2;
        self.z2 = self.b * x - self.a2 * y;
        y
    }
}

struct Detector {
    high: Filter,
    low: Filter,
    floor: f32,
    run: u8,
    previous: [f32; FRAME / 6],
}
impl Default for Detector {
    fn default() -> Self {
        Self {
            high: Filter::new(100., true),
            low: Filter::new(4000., false),
            floor: -60.,
            run: 0,
            previous: [0.; FRAME / 6],
        }
    }
}
impl Detector {
    fn analyze(&mut self, frame: &Frame) -> (bool, bool) {
        let total = power(frame);
        let mut band = 0.;
        let mut pitch = [0.; FRAME / 3];
        pitch[..FRAME / 6].copy_from_slice(&self.previous);
        for (i, &x) in frame.iter().enumerate() {
            let y = self.low.run(self.high.run(x));
            band += y * y;
            pitch[FRAME / 6 + i / 6] += y / 6.;
        }
        let current = &pitch[FRAME / 6..];
        self.previous.copy_from_slice(current);
        let band = (band / FRAME as f32).min(total);
        let level = db(band);
        let active = self.run >= 3;
        let above = level > (self.floor + if active { 5. } else { 9. }).max(-60.)
            && band > total * if active { 0.25 } else { 0.4 };
        // At 8 kHz, compare 20 ms with itself one pitch period earlier.
        // Energy alone also accepts desk knocks, broadband hiss and typing.
        // Require successive voiced frames before opening, then let consonants
        // and pauses through using the gate's hangover.
        let periodic = above
            && (16..=106).any(|lag| {
                let earlier = &pitch[FRAME / 6 - lag..FRAME / 3 - lag];
                let mut dot = 0.;
                let mut a = 0.;
                let mut b = 0.;
                for (&x, &y) in current.iter().zip(earlier) {
                    dot += x * y;
                    a += x * x;
                    b += y * y;
                }
                let limit = if active { 0.34 } else { 0.52 };
                dot > 0. && dot * dot > limit * limit * a * b && b > a * 0.18 && a > b * 0.18
            });
        self.run = if periodic {
            self.run.saturating_add(1)
        } else {
            0
        };
        if periodic {
            if self.floor < -50. {
                self.floor += (level - self.floor).clamp(0., 6.) * 0.002;
            }
        } else {
            self.floor += (level - self.floor) * if level < self.floor { 0.3 } else { 0.1 };
        }
        (self.run >= 3, periodic)
    }
}

// WPF stores a single calibration as level;ceiling;device. Keep the actual
// endpoint name here so switching the default input can't reuse its gain.
#[derive(Default)]
pub(super) struct Calibration {
    microphone: String,
    pub learned: Option<(f32, f32)>,
}
impl Calibration {
    pub fn load(microphone: String, saved: &str) -> Self {
        let mut fields = saved.splitn(3, ';');
        let learned = (|| {
            let level = fields.next()?.parse::<f32>().ok()?;
            let ceiling = fields.next()?.parse::<f32>().ok()?;
            if microphone.is_empty()
                || fields.next()? != microphone
                || !(-80.0..=0.).contains(&level)
                || !ceiling.is_finite()
            {
                return None;
            }
            Some((level, ceiling.clamp(0., 30.)))
        })();
        Self {
            microphone,
            learned,
        }
    }
    pub fn saved(&self) -> Option<String> {
        let (level, ceiling) = self.learned?;
        (!self.microphone.is_empty())
            .then(|| format!("{level:.1};{ceiling:.1};{}", self.microphone))
    }
}

// Use the speech level over many voiced frames, never the level of a pause.
// Interpolate changes across the frame. Only boost quiet sources. A limited
// peak is allowed, but sustained limiting gradually reduces the gain cap.
struct Level {
    speech: Option<f32>,
    recent: Option<f32>,
    louder: usize,
    learned: usize,
    gain_db: f32,
    max_db: f32,
    limiter: f32,
    moving: bool,
}
impl Default for Level {
    fn default() -> Self {
        Self {
            speech: None,
            recent: None,
            louder: 0,
            learned: 0,
            gain_db: 0.,
            max_db: 30.,
            limiter: 1.,
            moving: false,
        }
    }
}
impl Level {
    fn apply(&mut self, frame: &mut Block, confident: bool) {
        if confident {
            let sample = db(power(frame));
            if sample >= -80. {
                self.learn(sample);
            }
        }
        self.adjust(frame);
    }
    fn learn(&mut self, sample: f32) {
        // A closer microphone has to stay 15 dB louder for two seconds
        // before replacing the learned level. Never relearn from a pause.
        let recent = self.recent.get_or_insert(sample);
        *recent += (sample - *recent) / 50.;
        self.louder =
            if self.learned >= 100 && self.speech.is_some_and(|level| *recent - level > 15.) {
                self.louder + 1
            } else {
                0
            };
        if self.louder >= 200 {
            self.speech = None;
            self.learned = 0;
            self.louder = 0;
        }
        let avg = self.speech.get_or_insert(sample);
        if sample > *avg - 20. {
            self.learned = (self.learned + 1).min(1000);
            *avg += (sample - *avg) / self.learned as f32;
        }
    }
    fn adjust(&mut self, frame: &mut Block) {
        let desired = self
            .speech
            .map_or(self.gain_db, |db| (-23. - db).clamp(0., self.max_db));
        let difference = desired - self.gain_db;
        self.moving = difference.abs() > if self.moving { 0.25 } else { 3. };
        let step = if self.learned < 100 {
            0.5
        } else if self.moving {
            0.02
        } else {
            0.
        };
        let start = 10f32.powf(self.gain_db / 20.);
        self.gain_db += difference.clamp(-step, step);
        let end = 10f32.powf(self.gain_db / 20.);
        let peak = frame.iter().map(|x| x.abs()).fold(0., f32::max) * start.max(end);
        let ceiling = (0.95 / peak.max(0.95)).min(1.);
        let limit = self.limiter.min(ceiling);
        self.limiter = (limit + 0.06).min(ceiling);
        if limit < 0.89 && self.gain_db > 0. {
            self.max_db = (self.max_db.min(self.gain_db) - 0.02).max(0.);
        } else {
            self.max_db = (self.max_db + 0.0002).min(30.);
        }
        for (i, x) in frame.iter_mut().enumerate() {
            let t = (i + 1) as f32 / BLOCK as f32;
            *x *= (start + t * (end - start)) * (limit + t * (self.limiter - limit));
        }
    }
}

// Complementary bands add back to the original signal at unity. Estimate the
// noise in each band between words and suppress bands near that floor. During
// speech limit attenuation to protect quiet consonants and word onsets.
struct Noise {
    bands: [Filter; 4],
    floor: [f32; 5],
    gain: [f32; 5],
}
impl Default for Noise {
    fn default() -> Self {
        Self {
            bands: [180., 650., 2000., 5500.].map(|hz| Filter::new(hz, false)),
            floor: [1e-8; 5],
            gain: [1.; 5],
        }
    }
}
impl Noise {
    fn process(&mut self, frame: &mut Frame, protect: bool) {
        let mut powers = [0.; 5];
        let mut separated = [[0.; 5]; FRAME];
        for (&x, parts) in frame.iter().zip(&mut separated) {
            let mut previous = 0.;
            for (filter, part) in self.bands.iter_mut().zip(parts.iter_mut()) {
                let low = filter.run(x);
                *part = low - previous;
                previous = low;
            }
            parts[4] = x - previous;
            for (sum, &value) in powers.iter_mut().zip(parts.iter()) {
                *sum += value * value;
            }
        }
        frame.fill(0.);
        for (i, sum) in powers.iter().enumerate() {
            let energy = sum / FRAME as f32;
            let floor = &mut self.floor[i];
            if !protect {
                *floor += (energy - *floor) * if energy < *floor { 0.25 } else { 0.08 };
            }
            let gain = (1. - 1.6 * *floor / (energy + 1e-12))
                .clamp(if protect { 0.40 } else { 0.055 }, 1.);
            let start = self.gain[i];
            self.gain[i] += (gain - start) * if gain > start { 1. } else { 0.4 };
            let ramp = if gain > start { 96. } else { FRAME as f32 };
            for (j, (x, parts)) in frame.iter_mut().zip(&separated).enumerate() {
                *x += parts[i] * (start + (self.gain[i] - start) * ((j + 1) as f32 / ramp).min(1.));
            }
        }
    }
}

pub(super) struct Processor {
    rumble: Filter,
    detector: Detector,
    silero: Option<Box<silero::Speech>>,
    level: Level,
    noise: Noise,
    native: Option<Box<super::native::Denoisers>>,
    mode: Option<Processing>,
    clean: Detector,
    tail: u8,
}
impl Default for Processor {
    fn default() -> Self {
        Self {
            rumble: Filter::new(60., true),
            detector: Default::default(),
            silero: None,
            level: Default::default(),
            noise: Default::default(),
            native: None,
            mode: None,
            clean: Default::default(),
            tail: 0,
        }
    }
}
impl Processor {
    pub fn restore_onset(
        &self,
        previous: &mut std::collections::VecDeque<Frame>,
        latest: &mut Frame,
    ) {
        if let Some(native) = &self.native {
            native.onset.restore(previous, latest);
        }
    }
    pub fn restore(&mut self, calibration: &Calibration) {
        if let Some((speech, max_db)) = calibration.learned {
            self.level = Level {
                speech: Some(speech),
                max_db,
                learned: 1000,
                gain_db: (-23. - speech).clamp(0., max_db),
                ..Default::default()
            };
        }
    }
    // An early estimate may be movie dialogue leaking into the microphone,
    // or the voice held down by AEC3. Preserve established calibrations.
    pub fn recheck_level(&mut self, forget: bool) {
        self.level.max_db = 30.;
        if self.level.learned < 1000 {
            self.level.learned = 0;
            if forget {
                self.level.speech = None;
                self.level.recent = None;
            }
        }
    }
    pub fn learned(&self) -> Option<(f32, f32)> {
        Some((self.level.speech?, self.level.max_db))
    }
    pub fn reset(&mut self) {
        // A quick mute invalidates all samples, but the gain belongs to the
        // device. Preserve it so push-to-talk doesn't reset every sentence.
        let level = std::mem::take(&mut self.level);
        let mut silero = self.silero.take();
        if let Some(detector) = &mut silero {
            detector.reset(false);
        }
        *self = Self {
            level,
            silero,
            ..Default::default()
        };
    }

    #[cfg(test)]
    pub(super) fn use_pitch_detector(&mut self, mode: Processing) {
        self.configure(mode);
        self.silero = None;
    }

    fn configure(&mut self, mode: Processing) {
        self.mode = Some(mode);
        self.native = super::native::Denoisers::open(mode);
        if let Some(detector) = &mut self.silero {
            detector.reset(self.native.is_some());
        } else {
            self.silero = silero::Speech::open(self.native.is_some());
        }
    }

    pub fn process(&mut self, frame: &mut Frame, mode: Processing) -> (bool, f32) {
        if self.mode != Some(mode) {
            self.configure(mode);
        }
        if mode != Processing::Off {
            for x in frame.iter_mut() {
                *x = self.rumble.run(*x);
            }
        }
        let (mut speech, voiced) = if self.silero.is_none() {
            self.detector.analyze(frame)
        } else {
            (false, false)
        };
        let mut restored = false;
        for block in frame.as_chunks_mut::<BLOCK>().0 {
            let probability = self.silero.as_mut().and_then(|vad| vad.hear(block));
            if probability.is_none() {
                self.silero = None;
            }
            let mut raw = None;
            let mut rescued = false;
            if mode != Processing::Off {
                // Raw Silero confidence sets input gain and guides the voice guard.
                self.level
                    .apply(block, probability.map_or(speech, |p| p >= 0.6));
                if let Some(engine) = &mut self.native {
                    if let Some((aligned, recovered)) =
                        engine.process(block, probability, voiced, self.level.gain_db)
                    {
                        raw = Some(aligned);
                        rescued = recovered;
                        restored |= rescued;
                    } else {
                        self.native = None;
                    }
                }
            }
            if let Some(detector) = &mut self.silero {
                speech = detector.decide(block, raw.as_ref(), rescued, self.level.speech.is_some());
            }
        }
        if self.silero.is_none() && self.native.is_some() {
            speech = restored || self.clean.analyze(frame).0;
        }
        if self.native.is_none() && mode == Processing::Standard {
            self.tail = if voiced || speech {
                7
            } else {
                self.tail.saturating_sub(1)
            };
            self.noise.process(frame, self.tail != 0);
        }
        (speech, ((db(power(frame)) + 60.) / 50.).clamp(0., 1.))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reset_clears_every_delayed_sample_and_raw_mode_preserves_input() {
        let mut processor = Processor::default();
        for mode in [Processing::Standard, Processing::Light, Processing::Off] {
            for n in 0..16 {
                let input = std::array::from_fn(|i| 0.2 * ((i + n * FRAME) as f32 * 0.04).sin());
                let mut output = input;
                processor.process(&mut output, mode);
                if mode == Processing::Off {
                    assert_eq!(input, output);
                }
                assert!(output.iter().all(|x| x.is_finite() && x.abs() <= 1.));
            }
            let dir = std::env::current_exe().unwrap();
            let packaged = |name: &str| {
                dir.parent()
                    .unwrap()
                    .join(libloading::library_filename(name))
                    .is_file()
            };
            let available = mode != Processing::Off
                && (packaged("rnnoise")
                    || (mode == Processing::Standard && packaged("deepfilter")));
            assert_eq!(processor.native.is_some(), available);
            processor.reset();
            for _ in 0..10 {
                let mut output = [0.; FRAME];
                let (speech, _) = processor.process(&mut output, mode);
                assert!(!speech && power(&output) < 1e-9);
            }
        }
    }
    #[test]
    fn voice_level_stays_with_the_input_and_respects_the_learned_ceiling() {
        let mic = "Desk; Mic";
        let saved = "-45.0;12.5;Desk; Mic";
        let valid = Calibration::load(mic.into(), saved);
        assert_eq!(valid.saved().as_deref(), Some(saved));
        assert!(Calibration::load("Other".into(), saved).learned.is_none());
        for malformed in [
            "NaN;12.5;Desk; Mic",
            "-40;inf;Desk; Mic",
            "-90;10;Desk; Mic",
        ] {
            assert!(Calibration::load(mic.into(), malformed).learned.is_none());
        }
        let mut processor = Processor::default();
        processor.restore(&valid);
        processor.reset();
        assert_eq!(processor.level.gain_db, 12.5);
        assert_eq!(processor.learned(), Some((-45., 12.5)));
    }

    #[test]
    fn quiet_pauses_and_short_peaks_do_not_trigger_recalibration() {
        let mut level = Level::default();
        for _ in 0..1200 {
            level.learn(-55.);
        }
        for _ in 0..40 {
            level.learn(-24.);
        }
        for _ in 0..400 {
            level.learn(-79.);
        }
        assert!(level.speech.unwrap() < -53.);
        for _ in 0..420 {
            level.learn(-24.);
        }
        assert!((level.speech.unwrap() + 24.).abs() < 0.01);
    }
}
