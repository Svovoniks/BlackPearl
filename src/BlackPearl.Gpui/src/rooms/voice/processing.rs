//! Frame analysis and gain control for both the microphone test and room voice.
//! All time constants here are in 20 ms frames at 48 kHz.
use super::{FRAME, Frame, RATE};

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
struct Filter {
    b: f32,
    middle: f32,
    a1: f32,
    a2: f32,
    z1: f32,
    z2: f32,
}
impl Filter {
    fn new(hz: f32, high_pass: bool) -> Self {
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
    fn run(&mut self, x: f32) -> f32 {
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

// Use the speech level over many voiced frames, never the level of a pause.
// Interpolate changes across the frame. Only boost quiet sources. A limited
// peak is allowed, but sustained limiting gradually reduces the gain cap.
struct Level {
    speech: Option<f32>,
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
            learned: 0,
            gain_db: 0.,
            max_db: 30.,
            limiter: 1.,
            moving: false,
        }
    }
}
impl Level {
    fn apply(&mut self, frame: &mut Frame, confident: bool) {
        if confident {
            let sample = db(power(frame));
            let avg = self.speech.get_or_insert(sample);
            if sample > *avg - 20. {
                self.learned = (self.learned + 1).min(500);
                *avg += (sample - *avg) / self.learned as f32;
            }
        }
        let desired = self
            .speech
            .map_or(0., |db| (-23. - db).clamp(0., self.max_db));
        let difference = desired - self.gain_db;
        self.moving = difference.abs() > if self.moving { 0.25 } else { 3. };
        let step = if self.learned <= 50 {
            1.
        } else if self.moving {
            0.04
        } else {
            0.
        };
        let start = 10f32.powf(self.gain_db / 20.);
        self.gain_db += difference.clamp(-step, step);
        let end = 10f32.powf(self.gain_db / 20.);
        let peak = frame.iter().map(|x| x.abs()).fold(0., f32::max) * start.max(end);
        let ceiling = (0.95 / peak.max(0.95)).min(1.);
        let limit = self.limiter.min(ceiling);
        self.limiter = (limit + 0.12).min(ceiling);
        if limit < 0.89 && self.gain_db > 0. {
            self.max_db = (self.max_db.min(self.gain_db) - 0.04).max(0.);
        } else {
            self.max_db = (self.max_db + 0.0004).min(30.);
        }
        for (i, x) in frame.iter_mut().enumerate() {
            let t = (i + 1) as f32 / FRAME as f32;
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
    level: Level,
    noise: Noise,
    tail: u8,
}
impl Default for Processor {
    fn default() -> Self {
        Self {
            rumble: Filter::new(60., true),
            detector: Default::default(),
            level: Default::default(),
            noise: Default::default(),
            tail: 0,
        }
    }
}
impl Processor {
    pub fn process(&mut self, frame: &mut Frame, mode: Processing) -> (bool, f32) {
        if mode != Processing::Off {
            for x in frame.iter_mut() {
                *x = self.rumble.run(*x);
            }
        }
        let (speech, voiced) = self.detector.analyze(frame);
        if mode != Processing::Off {
            if voiced {
                self.tail = 7;
            } else {
                self.tail = self.tail.saturating_sub(1);
            }
            if mode == Processing::Standard {
                self.noise.process(frame, self.tail != 0);
            }
            self.level.apply(frame, speech);
        }
        (speech, ((db(power(frame)) + 60.) / 50.).clamp(0., 1.))
    }
}
