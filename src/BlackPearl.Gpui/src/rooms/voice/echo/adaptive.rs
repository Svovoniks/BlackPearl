//! The partitioned frequency-domain Kalman filter in Desktop/VoiceEcho.cs.
//! Learn one 10 ms slice of the room response per partition. Overlap-save
//! makes the estimate causal, with no additional microphone buffering.
use super::super::{BLOCK, fourier::*};
const PARTS: usize = 24;
const SHARE: f32 = BLOCK as f32 / SIZE as f32;
const LASTING: f32 = 0.9995 * 0.9995;
const COMPARE: usize = 50;

pub(super) struct Filter {
    fft: Fourier,
    played: [f32; SIZE],
    history: Vec<Spectrum>,
    response: Vec<Spectrum>,
    uncertainty: Vec<[f32; BINS]>,
    hearing: [f32; BINS],
    head: usize,
    tidy: usize,
    blocks: usize,
    earlier: Vec<Spectrum>,
    pub skew: f64,
    comparisons: usize,
    proof: bool,
    initial: [f32; 30],
    measured: usize,
    pub reduction: f32,
    failing: usize,
    excess: f32,
    louder: usize,
}

impl Filter {
    pub fn new() -> Self {
        Self {
            fft: Fourier::new(),
            played: [0.; SIZE],
            history: vec![SILENCE; PARTS],
            response: vec![SILENCE; PARTS],
            uncertainty: vec![[1.; BINS]; PARTS],
            hearing: [0.; BINS],
            head: 0,
            tidy: 0,
            blocks: 0,
            earlier: vec![SILENCE; PARTS],
            skew: 0.,
            comparisons: 0,
            proof: false,
            initial: [0.; 30],
            measured: 0,
            reduction: 0.,
            failing: 0,
            excess: 0.,
            louder: 0,
        }
    }
    pub fn reset(&mut self) {
        self.history.fill(SILENCE);
        self.played.fill(0.);
        self.response.fill(SILENCE);
        self.hearing.fill(0.);
        self.excess = 0.;
        self.louder = 0;
        self.relearn();
    }
    fn relearn(&mut self) {
        self.uncertainty.fill([1.; BINS]);
        self.reduction = 0.;
        self.measured = 0;
        self.failing = 0;
        self.blocks = 0;
        self.proof = false;
    }

    pub fn process(&mut self, mic: &mut [f32; BLOCK], speakers: &[f32; BLOCK]) {
        self.played.copy_within(BLOCK.., 0);
        self.played[SIZE - BLOCK..].copy_from_slice(speakers);
        self.head = (self.head + PARTS - 1) % PARTS;
        self.fft.forward(&self.played, &mut self.history[self.head]);

        let mut estimate = SILENCE;
        let mut expected = [0.; BINS];
        for part in 0..PARTS {
            let x = &self.history[(self.head + part) % PARTS];
            let w = &self.response[part];
            let p = &self.uncertainty[part];
            for bin in 0..BINS {
                estimate[bin].accumulate(w[bin].times(x[bin]), 1.);
                expected[bin] += SHARE * x[bin].power() * p[bin];
            }
        }
        self.fft.inverse(&estimate);
        let mut error = [0.; BLOCK];
        let (mut left, mut heard, mut predicted, mut playing) = (0., 0., 0., 0.);
        for i in 0..BLOCK {
            let echo = self.fft.data[SIZE - BLOCK + i].re / SIZE as f32;
            error[i] = mic[i] - echo;
            left += error[i] * error[i];
            heard += mic[i] * mic[i];
            predicted += echo * echo;
            playing += speakers[i] * speakers[i];
        }

        // A local voice increases the error without changing the speaker
        // signal. Slow the update in these bins so we don't learn the voice.
        let mut residual = SILENCE;
        self.fft.forward(&error, &mut residual);
        let mut pace = [0.; BINS];
        for bin in 0..BINS {
            let now = residual[bin].power();
            let hearing = &mut self.hearing[bin];
            *hearing = 0.9 * *hearing + 0.1 * now;
            pace[bin] = SHARE / (expected[bin] + hearing.max(now) + 1e-10);
        }
        for part in 0..PARTS {
            let x = &self.history[(self.head + part) % PARTS];
            let w = &mut self.response[part];
            let p = &mut self.uncertainty[part];
            for bin in 0..BINS {
                let step = p[bin] * pace[bin];
                w[bin].accumulate(x[bin].conj().times(residual[bin]), step);
                p[bin] = LASTING * (1. - SHARE * step * x[bin].power()) * p[bin]
                    + (1. - LASTING) * w[bin].power();
            }
        }
        // Remove circular wraparound from every partition once per 60 ms.
        for _ in 0..4 {
            self.fft.constrain(&mut self.response[self.tidy]);
            self.tidy = (self.tidy + 1) % PARTS;
        }
        self.excess = 0.98 * self.excess + 0.02 * (left - 2. * heard);
        self.louder = if self.excess > 0. { self.louder + 1 } else { 0 };
        if self.louder >= 100 || !left.is_finite() {
            self.reset();
            return;
        }
        *mic = error;
        self.blocks += 1;
        if self.blocks.is_multiple_of(COMPARE) {
            self.follow_clock();
        }
        if playing > BLOCK as f32 * 1e-7 && predicted > 0.5 * heard {
            self.observe(10. * ((heard + 1e-9) / (left + 1e-9)).log10());
        }
    }

    fn observe(&mut self, db: f32) {
        // Track the 80th percentile. Simultaneous speech can make an
        // excellent estimate look poor if we look at just one block.
        if self.measured < self.initial.len() {
            self.initial[self.measured] = db;
            self.measured += 1;
            let sorted = &mut self.initial[..self.measured];
            sorted.sort_unstable_by(f32::total_cmp);
            if self.measured >= 5 {
                self.reduction = sorted[(self.measured - 1) * 4 / 5];
            }
        } else {
            self.reduction += if db < self.reduction { -0.06 } else { 0.24 };
        }
        self.proof |= db >= 6.;
        self.failing = if db < 3. { self.failing + 1 } else { 0 };
        if self.failing >= 25 {
            self.relearn();
        }
    }

    fn follow_clock(&mut self) {
        // Rotation of the learned response between neighbouring speech
        // frequencies measures relative drift of the two sample clocks.
        if self.blocks > 200 {
            let mut cross = [Bin::ZERO; 84];
            for (old, new) in self.earlier.iter().zip(&self.response) {
                for (i, z) in cross.iter_mut().enumerate() {
                    z.accumulate(old[i + 2].conj().times(new[i + 2]), 1.);
                }
            }
            let mut turn = Bin::ZERO;
            for pair in cross.windows(2) {
                turn.accumulate(pair[0].conj().times(pair[1]), 1.);
            }
            let later =
                -(SIZE as f64) * (turn.im as f64).atan2(turn.re as f64) / std::f64::consts::TAU;
            if later.abs() < 5. {
                let (speed, limit) = if self.comparisons >= 20 {
                    (0.05, 1e-6)
                } else {
                    (0.3, 2e-5)
                };
                let delta = speed * later / (COMPARE * BLOCK) as f64;
                self.skew = (self.skew - delta.clamp(-limit, limit)).clamp(-3e-4, 3e-4);
            }
            self.comparisons += usize::from(self.proof);
            self.proof = false;
        }
        self.earlier.copy_from_slice(&self.response);
    }
}
