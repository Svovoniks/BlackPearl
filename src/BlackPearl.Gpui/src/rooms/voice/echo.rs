//! Align the speaker stream with the microphone by normalized correlation,
//! then learn the gain, reflections and clock drift of the acoustic path.
//! Keep the two immediate matches available during filter acquisition.
mod adaptive;
mod apm;
mod clock;
mod presence;
mod switch;
use super::BLOCK;
use super::{FRAME, Frame, Processing, processing::power};
use adaptive::Filter;
use clock::Clock;
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};

const HISTORY: usize = FRAME * 16;
const STRIDE: usize = 8;

#[derive(Default)]
struct Path {
    offset: usize,
    gain: f32,
    missed: usize,
    delay: Option<usize>,
}
fn fit(input: &[f32], reference: &[f32]) -> (f32, f32) {
    let (mut dot, mut a, mut b) = (0., 0., 0.);
    for (&x, &y) in input.iter().zip(reference) {
        dot += x * y;
        a += x * x;
        b += y * y;
    }
    if b < 1e-8 * input.len() as f32 || a < 1e-10 {
        return (0., 0.);
    }
    (dot * dot / (a * b), dot / b)
}
impl Path {
    fn locate(input: &Frame, history: &[f32]) -> usize {
        let mut coarse = [0.; FRAME / STRIDE];
        let mut reference = [0.; HISTORY / STRIDE];
        for (samples, averaged) in [(&input[..], &mut coarse[..]), (history, &mut reference[..])] {
            for (chunk, avg) in samples.as_chunks::<STRIDE>().0.iter().zip(averaged) {
                *avg = chunk.iter().sum::<f32>();
            }
        }
        let (mut offset, mut best) = (0, 0.);
        for (i, candidate) in reference.windows(coarse.len()).enumerate() {
            let score = fit(&coarse, candidate).0;
            if score > best {
                best = score;
                offset = i * STRIDE;
            }
        }
        offset
    }

    fn subtract(&mut self, frame: &mut Frame, history: &[f32], search: bool) -> bool {
        let locked = self.gain != 0.;
        let mut at = self.offset;
        let mut score = 0.;
        let mut scale = 0.;
        let mut measure = |offset: usize, radius: usize| {
            for index in offset.saturating_sub(radius)..=(offset + radius).min(HISTORY - FRAME) {
                let (s, g) = fit(frame, &history[index..index + FRAME]);
                if s > score {
                    at = index;
                    score = s;
                    scale = g;
                }
            }
            score
        };
        let local = if locked { measure(self.offset, 2) } else { 0. };
        if local < 0.25 && search {
            measure(Self::locate(frame, history), STRIDE);
        }
        self.delay = (score > 0.12 && scale.abs() < 4.).then_some(HISTORY - FRAME - at);
        let same = locked && self.offset.abs_diff(at) <= 2;
        if score > 0.52 && scale.abs() < 4. {
            self.gain = if same && score < 0.92 {
                0.9 * self.gain + 0.1 * scale
            } else {
                scale
            };
            self.offset = at;
            self.missed = 0;
        } else if locked {
            self.missed += 1;
            if self.missed > 50 {
                *self = Self::default();
                return false;
            }
            if !same
                || score < 0.032
                || scale * self.gain <= 0.
                || self.gain.abs() > 1.6 * scale.abs()
            {
                return false;
            }
            self.offset = at;
        } else {
            return false;
        }
        for (x, y) in frame.iter_mut().zip(&history[self.offset..]) {
            *x -= self.gain * y;
        }
        true
    }
}

pub(crate) struct Echo {
    reference: Receiver<Frame>,
    history: Vec<f32>,
    primary: Path,
    reflection: Path,
    tick: usize,
    adaptive: Option<Box<Adaptive>>,
    missed: usize,
    native: Option<Box<switch::Native>>,
    started: bool,
    pub(super) remembered: Option<bool>,
}
impl Echo {
    pub(crate) fn new() -> (SyncSender<Frame>, Self) {
        let (tx, reference) = sync_channel(16);
        (
            tx,
            Self {
                reference,
                history: vec![0.; HISTORY],
                primary: Default::default(),
                reflection: Default::default(),
                tick: 0,
                adaptive: None,
                missed: 0,
                native: None,
                started: false,
                remembered: None,
            },
        )
    }
    // A mute can begin and end before another capture frame arrives.
    // Clear the held 238 samples even when no muted frame was processed.
    pub(super) fn reset(&mut self) {
        self.native = None;
        self.started = false;
        self.adaptive = None;
        self.primary = Path::default();
        self.reflection = Path::default();
        self.tick = 0;
        self.missed = 0;
        self.history.fill(0.);
        while self.reference.try_recv().is_ok() {}
    }

    pub(super) fn process(
        &mut self,
        frame: &mut Frame,
        mode: Processing,
        processor: &mut super::processing::Processor,
    ) {
        if mode == Processing::Off {
            self.reset();
            return;
        }
        if !self.started {
            self.native = switch::Native::open(self.remembered);
            self.started = true;
        }
        let direct = *frame;
        self.subtract(frame, mode);
        if let Some(native) = &mut self.native {
            let reduction = self
                .adaptive
                .as_ref()
                .filter(|a| a.selected)
                .map_or(0., |a| a.filter.reduction);
            if reduction >= 6. && power(&direct) > 4. * power(frame) {
                native.presence.proven();
            }
            if let Some(clean) = native.process(direct, *frame, reduction, processor) {
                *frame = clean;
                self.remembered = native.presence.remembered;
            } else {
                // The aligned portable subtraction is already available.
                self.native = None;
            }
        }
    }

    pub(super) fn subtract(&mut self, frame: &mut Frame, mode: Processing) {
        self.tick = self.tick.wrapping_add(1);
        let mut written = 0;
        while let Ok(played) = self.reference.try_recv() {
            if let Some(native) = &mut self.native
                && native.render(&played).is_none()
            {
                self.native = None;
            }
            self.history.copy_within(FRAME.., 0);
            self.history[HISTORY - FRAME..].copy_from_slice(&played);
            written += FRAME;
        }
        self.missed = if written == 0 {
            self.missed.saturating_add(1)
        } else {
            0
        };
        if self.missed == 8
            && let Some(native) = &mut self.native
        {
            native.presence.reset_render();
        }
        if mode == Processing::Off || self.missed >= 3 {
            self.history.fill(0.);
        }
        if !self.history.iter().any(|x| x.abs() > 0.0001) {
            self.adaptive = None;
            self.primary = Path::default();
            self.reflection = Path::default();
            return;
        }
        let mut mic = *frame;
        let search = self.tick % 4 == 1;
        if self.primary.subtract(frame, &self.history, search)
            && mode == Processing::Standard
            && power(frame) > 1e-9
        {
            self.reflection.subtract(frame, &self.history, search);
        }
        let delay = self.primary.delay;
        let active = match (&mut self.adaptive, delay) {
            (Some(active), _) => {
                if !active.clock.advance(written, delay, active.filter.skew) {
                    active.filter.reset();
                    active.selected = false;
                }
                active
            }
            (slot @ None, Some(delay)) => slot.insert(Box::new(Adaptive {
                filter: Filter::new(),
                clock: Clock::new(delay),
                selected: false,
            })),
            (None, None) => return,
        };
        let reference = active.clock.read(&self.history, active.filter.skew);
        let original = power(&mic);
        for (input, played) in mic
            .as_chunks_mut::<BLOCK>()
            .0
            .iter_mut()
            .zip(reference.as_chunks::<BLOCK>().0)
        {
            active.filter.process(input, played);
        }
        let remaining = power(&mic);
        // A switched output device or a lost loopback stream can make a
        // previously good prediction much louder than the microphone. Never
        // fade that prediction into a quiet or disconnected input.
        if original < 1e-9 || remaining > original * 2. {
            active.selected = false;
            return;
        }
        // Don't send the filter's initial guesses or amplify the microphone
        // after a sudden path change. Fade between sources over 20 ms.
        let use_filter =
            active.filter.reduction >= 3. && remaining <= power(frame) + original * 0.01;
        if use_filter == active.selected {
            if use_filter {
                *frame = mic;
            }
        } else {
            for (index, (sample, learned)) in frame.iter_mut().zip(mic).enumerate() {
                let t = (index + 1) as f32 / FRAME as f32;
                let weight = if use_filter { t } else { 1. - t };
                *sample += weight * (learned - *sample);
            }
            active.selected = use_filter;
        }
    }
}

struct Adaptive {
    filter: Filter,
    clock: Clock,
    selected: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speaker_clock_tracks_drift_and_releases_the_path_when_loopback_stops() {
        let (tx, mut echo) = Echo::new();
        let mut seed = 0xCAFE_u32;
        let samples: Vec<f32> = (0..FRAME * 350)
            .map(|_| {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                (seed as f32 / u32::MAX as f32 - 0.5) * 0.4
            })
            .collect();
        let mut input = 0.;
        let mut output = 0.;
        for (n, part) in samples.as_chunks::<FRAME>().0.iter().enumerate() {
            // A 20 ppm clock difference moves the echo by almost one
            // sample per second. Delay the echo by about 50 ms.
            let mut mic: Frame = std::array::from_fn(|i| {
                let at = ((n * FRAME + i) as f64 * 1.00002 - 2380.).max(0.);
                let a = at as usize;
                0.5 * (samples[a] + at.fract() as f32 * (samples[a + 1] - samples[a]))
            });
            tx.send(*part).unwrap();
            if n >= 300 {
                input += power(&mic);
            }
            echo.subtract(&mut mic, Processing::Light);
            if n >= 300 {
                output += power(&mic);
            }
        }
        let skew = echo.adaptive.as_ref().unwrap().filter.skew;
        assert!((skew - 20e-6).abs() < 3e-6, "skew {skew}");
        assert!(output < input / 20.);
        drop(tx);
        for _ in 0..3 {
            let mut quiet = [0.0001; FRAME];
            echo.subtract(&mut quiet, Processing::Light);
            assert!(power(&quiet) < 2e-8);
        }
        assert!(echo.adaptive.is_none());
    }

    #[test]
    fn staged_echo_path_preserves_direct_input_and_clears_delayed_samples_on_mute() {
        let exe = std::env::current_exe().unwrap();
        if !exe
            .parent()
            .unwrap()
            .join(libloading::library_filename("webrtc-apm"))
            .is_file()
        {
            return;
        }
        let (_tx, mut echo) = Echo::new();
        let mut processor = super::super::processing::Processor::default();
        let mut mic = [0.25; FRAME];
        echo.process(&mut mic, Processing::Light, &mut processor);
        assert_eq!(mic[..238], [0.; 238]);
        assert_eq!(mic[238..], [0.25; FRAME - 238]);
        echo.reset();
        let mut silence = [0.; FRAME];
        echo.process(&mut silence, Processing::Standard, &mut processor);
        assert_eq!(silence, [0.; FRAME]);
        let mut bypass = [0.25; FRAME];
        echo.process(&mut bypass, Processing::Off, &mut processor);
        assert_eq!(bypass, [0.25; FRAME]);
        assert!(echo.native.is_none());
    }

    #[test]
    fn speaker_queue_realigns_without_reading_past_either_edge() {
        let history = vec![0.25; HISTORY];
        for skew in [-3e-4, 3e-4] {
            for delay in [0, HISTORY - FRAME] {
                let mut clock = Clock::new(delay);
                for written in [0, FRAME, FRAME * 2, HISTORY, 0, 0, FRAME] {
                    clock.advance(written, Some(delay), skew);
                    let output = clock.read(&history, skew);
                    assert!(output.iter().all(|x| (x - 0.25).abs() < 1e-6));
                }
            }
        }
    }
}
