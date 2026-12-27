//! Distinguish leaking playback from a listener wearing headphones. As in
//! VoiceGuard.cs, compare one second of band-limited microphone and render
//! at 4 kHz, with room for the loopback to arrive up to 100 ms late.
use super::super::{
    Frame, RATE,
    fourier::{Bin, Fourier},
    processing::Filter,
};
const WINDOW: usize = 4000;
const HOP: usize = WINDOW / 2;
const EARLY: usize = WINDOW / 10;
const LATE: usize = WINDOW / 2;
const STEP: usize = RATE as usize / WINDOW;

struct Band {
    filters: [Filter; 3],
    samples: Vec<f32>,
}
impl Band {
    fn new(extra: usize) -> Self {
        Self {
            filters: [
                Filter::new(150., true),
                Filter::new(1400., false),
                Filter::new(1400., false),
            ],
            samples: vec![0.; WINDOW + EARLY + extra],
        }
    }
    fn push(&mut self, frame: &Frame) -> usize {
        let count = frame.len() / STEP;
        self.samples.copy_within(count.., 0);
        let start = self.samples.len() - count;
        for (part, out) in frame
            .as_chunks::<STEP>()
            .0
            .iter()
            .zip(&mut self.samples[start..])
        {
            for &x in part {
                *out = self.filters.iter_mut().fold(x, |y, f| f.run(y));
            }
        }
        count
    }
}
// The 2,401 possible alignments each span 4,000 samples. Compute their
// numerators together. Valid lags stay inside the speaker buffer, so one
// FFT covering that buffer suffices without wrapping the microphone.
const SIZE: usize = (WINDOW + EARLY + LATE).next_power_of_two();
struct Correlation {
    fft: Fourier<SIZE>,
    reference: Box<[Bin]>,
}
impl Default for Correlation {
    fn default() -> Self {
        Self {
            fft: Fourier::new(),
            reference: vec![Bin::ZERO; SIZE].into_boxed_slice(),
        }
    }
}
impl Correlation {
    fn measure(&mut self, heard: &[f32], played: &[f32]) {
        for (first, signal) in [(true, heard), (false, played)] {
            self.fft.data.fill(Bin::ZERO);
            for (bin, &x) in self.fft.data.iter_mut().zip(signal) {
                bin.re = x;
            }
            self.fft.transform();
            if first {
                std::mem::swap(&mut self.fft.data, &mut self.reference);
            }
        }
        // FFT of the conjugated cross spectrum gives the unscaled
        // inverse for real signals.
        for (z, mic) in self.fft.data.iter_mut().zip(&self.reference) {
            *z = mic.times(z.conj());
        }
        self.fft.transform();
    }
    fn at(&self, index: usize) -> f32 {
        self.fft.data[index].re / SIZE as f32
    }
}
pub(super) struct Presence {
    correlation: Correlation,
    microphone: Band,
    speakers: Band,
    since: usize,
    offsets: [Option<usize>; 2],
    quiet: usize,
    power: Option<f32>,
    pub(super) remembered: Option<bool>,
}
impl Default for Presence {
    fn default() -> Self {
        Self {
            microphone: Band::new(0),
            correlation: Correlation::default(),
            speakers: Band::new(LATE),
            since: 0,
            offsets: [None; 2],
            quiet: 0,
            power: None,
            remembered: None,
        }
    }
}
impl Presence {
    pub fn new(remembered: Option<bool>) -> Self {
        Self {
            remembered,
            ..Default::default()
        }
    }
    pub fn render(&mut self, played: &Frame) {
        self.speakers.push(played);
    }
    pub fn reset_render(&mut self) {
        self.speakers.samples.fill(0.);
    }
    pub fn proven(&mut self) {
        self.quiet = 0;
    }
    pub fn capture(&mut self, mic: &Frame) -> Option<f32> {
        self.since += self.microphone.push(mic);
        if self.since >= HOP {
            self.since = 0;
            let observation = compare(
                &self.microphone.samples[..WINDOW],
                &self.speakers.samples,
                &mut self.correlation,
            );
            self.observe(observation);
        }
        self.power.map(|value| 10. * value.log10())
    }
    fn observe(&mut self, observation: Option<(usize, f32, f32)>) {
        let earlier = self.offsets[0];
        self.offsets = [self.offsets[1], None];
        let Some((offset, similarity, power)) = observation else {
            return;
        };
        if similarity >= 0.25 {
            self.offsets[1] = Some(offset);
        }
        if similarity >= 0.7
            || (similarity >= 0.25
                && earlier.is_some_and(|old| old.abs_diff(offset) <= WINDOW / 1000))
        {
            self.quiet = 0;
            self.remembered = Some(true);
            self.power = Some(self.power.map_or(power, |p| p + (power - p) * 0.3));
        } else if self.remembered == Some(true) {
            self.quiet += 1;
            if self.quiet >= 20 {
                self.power = None;
                self.remembered = Some(false);
            }
        }
    }
}

fn dot(a: &[f32], b: &[f32]) -> f32 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

fn compare(
    heard: &[f32],
    played: &[f32],
    correlation: &mut Correlation,
) -> Option<(usize, f32, f32)> {
    let heard_power = dot(heard, heard);
    if heard_power < WINDOW as f32 * 1e-10
        || dot(played, played) < played.len() as f32 * 1e-6
        || heard
            .as_chunks::<{ WINDOW / 20 }>()
            .0
            .iter()
            .filter(|&s| dot(s, s) >= heard_power / 200.)
            .count()
            < 8
    {
        return None;
    }
    correlation.measure(heard, played);
    let mut power: f64 = played[..WINDOW].iter().map(|&x| f64::from(x).powi(2)).sum();
    let mut best = 0.;
    let mut index = 0;
    for (offset, window) in played.windows(WINDOW).enumerate() {
        if offset != 0 {
            power += f64::from(window[WINDOW - 1]).powi(2) - f64::from(played[offset - 1]).powi(2);
        }
        if power <= f64::from(heard_power) * 1e-9 {
            continue;
        }
        let score = correlation.at(offset).abs() / (heard_power * power as f32).sqrt();
        if score > best {
            best = score;
            index = offset;
        }
    }
    let found = &played[index..index + WINDOW];
    (dot(found, found) >= WINDOW as f32 * 1e-6).then_some((
        index,
        best,
        best * best * heard_power / WINDOW as f32,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn two_weak_matches_must_agree_across_non_overlapping_windows() {
        let mut p = Presence::default();
        p.observe(Some((58, 0.4, 0.01)));
        p.observe(Some((58, 0.4, 0.01)));
        assert!(p.power.is_none());
        p.observe(Some((62, 0.4, 0.01)));
        assert_eq!(p.power, Some(0.01));
        for _ in 0..19 {
            p.observe(Some((30, 0.1, 0.01)));
        }
        p.observe(None);
        assert!(p.power.is_some());
        p.observe(Some((30, 0.1, 0.01)));
        assert!(p.power.is_none());
    }
    #[test]
    fn remembered_echo_needs_twenty_conclusive_misses_to_clear() {
        let mut p = Presence {
            remembered: Some(true),
            ..Default::default()
        };
        for _ in 0..30 {
            p.observe(None);
        }
        assert_eq!(p.remembered, Some(true));
        for _ in 0..19 {
            p.observe(Some((40, 0.1, 0.1)));
        }
        assert_eq!(p.remembered, Some(true));
        p.observe(Some((40, 0.1, 0.1)));
        assert_eq!(p.remembered, Some(false));
        p.observe(Some((40, 0.9, 0.1)));
        assert_eq!(p.remembered, Some(true));
    }

    #[test]
    fn finds_an_inverted_echo_and_ignores_single_impulses() {
        let mut seed = 14419_u32;
        let playback: Vec<_> = (0..WINDOW + EARLY + LATE)
            .map(|_| {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                (seed as f32 / u32::MAX as f32 - 0.5) * 0.4
            })
            .collect();
        let mut mic = [0.; WINDOW];
        mic[55] = 0.6;
        let mut correlation = Correlation::default();
        assert!(compare(&mic, &playback, &mut correlation).is_none());
        for (i, x) in mic.iter_mut().enumerate() {
            *x = playback[1776 + i] * -0.4;
        }
        let (index, score, _) = compare(&mic, &playback, &mut correlation).unwrap();
        assert_eq!(index, 1776);
        assert!(score > 0.99);
        for index in [0, 1, 733, 1776, EARLY + LATE] {
            let direct = dot(&mic, &playback[index..index + WINDOW]);
            assert!((correlation.at(index) - direct).abs() < 0.0001);
        }
    }
}
