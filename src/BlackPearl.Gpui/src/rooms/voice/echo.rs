//! Align the speaker stream with the microphone by normalized correlation,
//! then subtract only a positively identified copy. A second delayed path in
//! standard mode can remove a strong reflection. Freeze the path estimates
//! when the local voice dominates.
use super::{FRAME, Frame, Processing, processing::power};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};

const HISTORY: usize = FRAME * 16;
const STRIDE: usize = 8;

#[derive(Default)]
struct Path {
    offset: usize,
    gain: f32,
    missed: usize,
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
            },
        )
    }
    pub(crate) fn process(&mut self, frame: &mut Frame, mode: Processing) {
        self.tick = self.tick.wrapping_add(1);
        let mut added = false;
        while let Ok(played) = self.reference.try_recv() {
            self.history.copy_within(FRAME.., 0);
            self.history[HISTORY - FRAME..].copy_from_slice(&played);
            added = true;
        }
        if !added {
            self.history.copy_within(FRAME.., 0);
            self.history[HISTORY - FRAME..].fill(0.);
        }
        if mode == Processing::Off
            || power(frame) < 1e-9
            || !self.history.iter().any(|x| x.abs() > 0.0001)
        {
            return;
        }
        let search = self.tick % 4 == 1;
        if self.primary.subtract(frame, &self.history, search)
            && mode == Processing::Standard
            && power(frame) > 1e-9
        {
            self.reflection.subtract(frame, &self.history, search);
        }
    }
}
