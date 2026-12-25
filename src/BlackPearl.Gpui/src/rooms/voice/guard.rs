//! VoiceGuard.cs. Limit noise removal during speech by estimating noise
//! between words in 24 auditory bands. A second, lighter model may recover
//! sustained quiet voiced sounds removed by the main denoiser.
use super::Frame;
use super::{BLOCK, Block, FRAME, RATE, fourier::*, processing::power};
use std::{collections::VecDeque, sync::LazyLock};

const BANDS: usize = 24;
struct Bands {
    edges: [usize; BANDS + 1],
    spread: [(usize, f32); BINS],
    window: [f32; FRAME],
}

static BANDS_PLAN: LazyLock<Bands> = LazyLock::new(|| {
    let scale = |hz: f64| (1. + 0.00437 * hz).log10();
    let mut edges = [0; BANDS + 1];
    for i in 1..BANDS {
        let hz = (10f64
            .powf(scale(100.) + (scale(20000.) - scale(100.)) * i as f64 / BANDS as f64)
            - 1.)
            / 0.00437;
        edges[i] = ((hz * SIZE as f64 / RATE as f64).round() as usize).max(edges[i - 1] + 1);
    }
    edges[BANDS] = BINS;
    let center = |i: usize| (edges[i] + edges[i + 1] - 1) as f32 * 0.5;
    let spread = std::array::from_fn(|bin| {
        let mut band = 0;
        while band < BANDS - 2 && bin as f32 >= center(band + 1) {
            band += 1;
        }
        let part = (bin as f32 - center(band)) / (center(band + 1) - center(band));
        (band, part.clamp(0., 1.))
    });
    let window = std::array::from_fn(|i| {
        use std::f64::consts::FRAC_PI_2;
        let sine = (FRAC_PI_2 * (i as f64 + 0.5) / BLOCK as f64).sin();
        (FRAC_PI_2 * sine * sine).sin() as f32
    });
    Bands {
        edges,
        spread,
        window,
    }
});

fn spectrum(fft: &mut Fourier, last: &mut Block, this: &Block) -> Spectrum {
    let mut signal = [0.; SIZE];
    for i in 0..BLOCK {
        signal[i] = last[i] * BANDS_PLAN.window[i];
        signal[BLOCK + i] = this[i] * BANDS_PLAN.window[BLOCK + i];
    }
    *last = *this;
    let mut out = SILENCE;
    fft.forward(&signal, &mut out);
    out
}

pub(super) struct Guard {
    fft: Fourier,
    raw: Block,
    clean: Block,
    light: Block,
    overlap: Block,
    noise: [f32; BANDS],
    recent: [f32; BANDS],
    weight: [f32; BANDS],
    gain: f32,
    probabilities: [f32; 20],
    index: usize,
    rescue: f32,
    rescued: usize,
}
impl Default for Guard {
    fn default() -> Self {
        Self {
            fft: Fourier::new(),
            raw: [0.; BLOCK],
            clean: [0.; BLOCK],
            light: [0.; BLOCK],
            overlap: [0.; BLOCK],
            noise: [1e-12; BANDS],
            recent: [0.; BANDS],
            weight: [0.; BANDS],
            gain: 0.,
            probabilities: [0.; 20],
            index: 0,
            rescue: 0.,
            rescued: 0,
        }
    }
}

impl Guard {
    pub fn process(
        &mut self,
        raw: &Block,
        clean: &mut Block,
        light: Option<&Block>,
        probability: f32,
        gain: f32,
        voiced: bool,
    ) -> bool {
        if gain != self.gain {
            let ratio = 10f32.powf((gain - self.gain) / 10.);
            for x in &mut self.noise {
                *x *= ratio;
            }
            self.gain = gain;
        }
        self.probabilities[self.index] = probability;
        self.index = (self.index + 1) % self.probabilities.len();
        let heard = self.probabilities.iter().copied().fold(0., f32::max);
        let presence = ((heard - 0.15) / 0.25).clamp(0., 1.);
        let raw = spectrum(&mut self.fft, &mut self.raw, raw);
        let mut kept = spectrum(&mut self.fft, &mut self.clean, clean);
        let other = light.map(|x| spectrum(&mut self.fft, &mut self.light, x));
        let energy = |bins: &[Bin]| bins.iter().map(|z| z.power()).sum::<f32>();
        let lost = voiced && other.is_some() && energy(&kept) * 31.6 < energy(&raw);
        self.rescued = if lost { self.rescued + 1 } else { 0 };
        self.rescue = if lost {
            1.
        } else if self.rescue * 0.7 < 0.01 {
            0.
        } else {
            self.rescue * 0.7
        };
        for (i, edge) in BANDS_PLAN.edges.windows(2).enumerate() {
            let before = energy(&raw[edge[0]..edge[1]]);
            let after = energy(&kept[edge[0]..edge[1]]);
            let floor = &mut self.noise[i];
            if presence == 0. && self.rescue == 0. {
                let tau = if before > *floor { 50. } else { 3000. };
                *floor += (before - *floor) * (1. - (-10f32 / tau).exp());
            }
            let allowed = *floor * 8.;
            self.recent[i] = after.max(self.recent[i] * 0.8);
            let mut mix = 0.;
            if presence > 0. && before - after > allowed {
                let wanted = (before - allowed).min(after + 2. * self.recent[i]).sqrt();
                mix = presence
                    * ((wanted - after.sqrt()) / (before.sqrt() - after.sqrt()).max(1e-12))
                        .clamp(0., 1.);
            }
            self.weight[i] = mix
                .min(self.weight[i] + 0.15)
                .max(self.weight[i] * (-0.25f32).exp());
        }
        for (i, &(band, part)) in BANDS_PLAN.spread.iter().enumerate() {
            let mix = self.weight[band] + part * (self.weight[band + 1] - self.weight[band]);
            kept[i].blend(raw[i], mix);
            if let Some(other) = &other {
                kept[i].blend(other[i], self.rescue);
            }
        }
        self.fft.inverse(&kept);
        let window = &BANDS_PLAN.window;
        for i in 0..BLOCK {
            clean[i] = self.overlap[i] + self.fft.data[i].re * window[i] / SIZE as f32;
            self.overlap[i] = self.fft.data[BLOCK + i].re * window[BLOCK + i] / SIZE as f32;
        }
        self.rescued >= 3
    }
}

struct Background {
    history: [f32; 200],
    index: usize,
    filled: usize,
}
impl Default for Background {
    fn default() -> Self {
        Self {
            history: [0.; 200],
            index: 0,
            filled: 0,
        }
    }
}
impl Background {
    fn quietest(&mut self, level: f32) -> f32 {
        let mut quiet = f32::INFINITY;
        for part in 0..self.filled / 50 {
            let start = self.index + self.history.len() - (part + 1) * 50;
            let mean = (start..start + 50)
                .map(|i| self.history[i % self.history.len()])
                .sum::<f32>()
                / 50.;
            quiet = quiet.min(mean);
        }

        self.history[self.index] = level;
        self.index = (self.index + 1) % self.history.len();
        self.filled = (self.filled + 1).min(self.history.len());
        quiet
    }
}

// Avoid rescuing constant electrical hum. Require 120 ms of strong model
// confidence at least 15 dB above the quietest recent half-second.
#[derive(Default)]
pub(super) struct Hum {
    room: Background,
    run: usize,
    hold: u8,
}
impl Hum {
    pub fn check(&mut self, input: &Block, voice: f32) -> bool {
        let level = power(input);
        let quiet = self.room.quietest(level);
        self.run = if voice >= 0.9 && level >= 10f32.powf(-3.6) && level >= 31.623 * quiet {
            self.run + 1
        } else {
            0
        };
        self.hold = if self.run >= 12 {
            5
        } else {
            self.hold.saturating_sub(1)
        };
        self.hold != 0
    }
}

// SpeechOnset restores a word's first consonant only while it is still
// inside the unsent Opus pre-roll. The denoiser can mistake it for noise
// well before enough of the following vowel has arrived to open the gate.
struct Mark {
    input: Block,
    stands: bool,
    taken: bool,
}
const KEPT: usize = 26;
pub(super) struct Onset {
    prior: Block,
    room: Background,
    marks: VecDeque<Mark>,
}
impl Default for Onset {
    fn default() -> Self {
        Self {
            prior: [0.; BLOCK],
            room: Background::default(),
            marks: VecDeque::with_capacity(KEPT),
        }
    }
}
impl Onset {
    pub fn add(&mut self, input: &Block, output: &Block) {
        // VoiceGuard's overlap-add delays the signal by one block.
        let input = std::mem::replace(&mut self.prior, *input);
        let heard = power(&input);
        let room = self.room.quietest(heard);
        let stands = heard >= 1e-4 && heard >= room * 15.849;
        let taken = stands && power(output) * 3.9811 <= heard;
        if self.marks.len() == KEPT {
            self.marks.pop_front();
        }
        self.marks.push_back(Mark {
            input,
            stands,
            taken,
        });
    }

    pub fn restore(&self, previous: &mut VecDeque<Frame>, latest: &mut Frame) {
        let count = self.marks.len().min((previous.len() + 1) * 2);
        let Some(newest) = self
            .marks
            .iter()
            .rev()
            .take(count.min(12))
            .take_while(|m| m.stands)
            .position(|m| m.taken)
        else {
            return;
        };
        let taken = self
            .marks
            .iter()
            .rev()
            .skip(newest)
            .take((count - newest).min(15))
            .take_while(|m| m.taken)
            .count();
        let oldest = newest + taken - 1;
        for (back, output) in std::iter::once(latest)
            .chain(previous.iter_mut().rev())
            .flat_map(|frame| frame.as_chunks_mut::<BLOCK>().0.iter_mut().rev())
            .enumerate()
            .take(oldest + 1)
        {
            if back + 1 < newest {
                continue;
            }
            let mark = &self.marks[self.marks.len() - back - 1];
            for (i, (x, &raw)) in output.iter_mut().zip(&mark.input).enumerate() {
                let share = (i + 1) as f32 / BLOCK as f32;
                let amount = if back == oldest {
                    share
                } else if back + 1 == newest {
                    1. - share
                } else {
                    1.
                };
                *x += amount * (raw - *x);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn words_recover_an_attenuated_start_inside_the_gate_only() {
        let mut onset = Onset::default();
        let quiet = [0.; BLOCK];
        let word = [0.02; BLOCK];
        for _ in 0..100 {
            onset.add(&quiet, &quiet);
        }
        onset.add(&word, &quiet);
        for _ in 0..4 {
            onset.add(&word, &quiet);
        }
        for _ in 0..2 {
            onset.add(&word, &word);
        }
        let mut previous = VecDeque::from([[0.; FRAME]; 4]);
        let mut current = [0.02; FRAME];
        onset.restore(&mut previous, &mut current);
        assert_eq!(previous[1], [0.; FRAME]);
        assert!(previous[2][0] < 0.001 && previous[2][BLOCK - 1] > 0.019);
        assert_eq!(previous[3], [0.02; FRAME]);
        assert_eq!(current, [0.02; FRAME]);
        onset.add(&quiet, &word);
        onset.add(&quiet, &quiet);
        let mut pause = [0.; FRAME];
        onset.restore(&mut previous, &mut pause);
        assert_eq!(pause, [0.; FRAME]);
    }
    #[test]
    fn matched_signals_reconstruct_after_one_block() {
        let mut guard = Guard::default();
        let mut previous = [0.; BLOCK];
        for n in 0..10 {
            let input = std::array::from_fn(|i| ((i + n * BLOCK) as f32 * 0.03).sin() * 0.4);
            let mut out = input;
            assert!(!guard.process(&input, &mut out, None, 1., 0., false));
            for (actual, expected) in out.iter().zip(previous) {
                assert!((actual - expected).abs() < 1e-5);
            }
            previous = input;
        }
    }
    #[test]
    fn hum_must_be_new_and_sustained_before_restoring_the_lighter_model() {
        let mut hum = Hum::default();
        let mut guard = Guard::default();
        for _ in 0..100 {
            assert!(!hum.check(&[0.001; BLOCK], 0.99));
        }
        let signal = [0.1; BLOCK];
        for i in 0..16 {
            let voiced = hum.check(&signal, 0.99);
            assert_eq!(voiced, i >= 11);
            let mut out = [0.; BLOCK];
            let rescued = guard.process(&signal, &mut out, Some(&signal), 0.99, 0., voiced);
            assert_eq!(rescued, i >= 13);
            if rescued {
                assert!(power(&out) > 0.009);
            }
        }
    }
}
