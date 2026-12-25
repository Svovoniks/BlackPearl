//! Read the speaker history at the microphone's clock rate. As in WPF's
//! SpeakerQueue, use a 16-tap windowed sinc and blend neighbouring phases.
use super::{FRAME, Frame};
use std::sync::LazyLock;

const TAPS: usize = 16;
const AHEAD: usize = TAPS / 2;
const PHASES: usize = 128;

static WEIGHTS: LazyLock<[[f32; TAPS]; PHASES + 1]> = LazyLock::new(|| {
    use std::f64::consts::{PI, TAU};
    std::array::from_fn(|phase| {
        let mut row = std::array::from_fn(|tap| {
            let x = tap as f64 - (AHEAD - 1) as f64 - phase as f64 / PHASES as f64;
            let angle = TAU * (x + AHEAD as f64) / TAPS as f64;
            let window = 0.35875 - 0.48829 * angle.cos() + 0.14128 * (2. * angle).cos()
                - 0.01168 * (3. * angle).cos();
            let sinc = if x == 0. {
                1.
            } else {
                (PI * x).sin() / (PI * x)
            };
            (window * sinc) as f32
        });
        let sum: f32 = row.iter().sum();
        for x in &mut row {
            *x /= sum;
        }
        row
    })
});

pub(super) struct Clock {
    delay: usize,
    available: f64,
}

impl Clock {
    pub fn new(delay: usize) -> Self {
        // Keep about 20 ms of causal delay in the learned response. The
        // callback supplies two 10 ms blocks at once, so reserve both.
        Self {
            delay,
            available: (delay.max(FRAME * 5 / 4) + AHEAD) as f64,
        }
    }
    pub fn advance(&mut self, written: usize, delay: Option<usize>, skew: f64) -> bool {
        self.available += written as f64;
        let target = delay.unwrap_or(self.delay);
        let anchor = Self::new(target);
        if self.delay.abs_diff(target) > FRAME * 3 / 2
            || self.available > (super::HISTORY - AHEAD) as f64
            || self.available > anchor.available + (FRAME * 6) as f64
            || self.available < FRAME as f64 * (1. + skew) + AHEAD as f64
        {
            *self = anchor;
            return false;
        }
        true
    }
    pub fn read(&mut self, history: &[f32], skew: f64) -> Frame {
        let rate = 1. + skew;
        let start = history.len() as f64 - self.available;
        self.available -= FRAME as f64 * rate;
        std::array::from_fn(|i| {
            let pos = start + i as f64 * rate;
            let index = pos.floor() as usize;
            let phase = pos.fract() * PHASES as f64;
            if phase == 0. {
                return history[index];
            }
            let lo = phase.floor() as usize;
            let part = phase.fract() as f32;
            let at = index - (AHEAD - 1);
            let mut sum = 0.;
            for tap in 0..TAPS {
                let a = WEIGHTS[lo][tap];
                let b = WEIGHTS[lo + 1][tap];
                sum += history[at + tap] * (a + part * (b - a));
            }
            sum
        })
    }
}
