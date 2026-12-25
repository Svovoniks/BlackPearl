//! Real FFT shared by acoustic echo subtraction and the voice guard.
use super::BLOCK;
use std::f32::consts::TAU;
pub(super) const SIZE: usize = 1024;
pub(super) const BINS: usize = SIZE / 2 + 1;
#[derive(Clone, Copy, Default)]
pub(super) struct Bin {
    pub(super) re: f32,
    pub(super) im: f32,
}
impl Bin {
    pub(super) const ZERO: Self = Self { re: 0., im: 0. };
    pub(super) fn blend(&mut self, with: Self, mix: f32) {
        self.re += mix * (with.re - self.re);
        self.im += mix * (with.im - self.im);
    }
    pub(super) fn power(self) -> f32 {
        self.re * self.re + self.im * self.im
    }
    pub(super) fn conj(self) -> Self {
        Self {
            re: self.re,
            im: -self.im,
        }
    }
    pub(super) fn times(self, other: Self) -> Self {
        Self {
            re: self.re * other.re - self.im * other.im,
            im: self.re * other.im + self.im * other.re,
        }
    }
    pub(super) fn accumulate(&mut self, z: Self, scale: f32) {
        self.re += z.re * scale;
        self.im += z.im * scale;
    }
}

pub(super) type Spectrum = [Bin; BINS];
pub(super) const SILENCE: Spectrum = [Bin::ZERO; BINS];

// Fixed-size radix-two FFT. Build the plan once, outside the processing
// loop. For a real signal the negative frequencies are redundant.
pub(super) struct Fourier<const N: usize = SIZE> {
    swaps: Vec<(usize, usize)>,
    roots: Box<[Bin]>,
    pub(super) data: Box<[Bin]>,
}
impl<const N: usize> Fourier<N> {
    pub(super) fn new() -> Self {
        assert!(N.is_power_of_two() && N > 1);
        let swaps = (0..N)
            .filter_map(|i| {
                let j = i.reverse_bits() >> (usize::BITS - N.ilog2());
                (i < j).then_some((i, j))
            })
            .collect();
        let roots = (0..N / 2)
            .map(|i| {
                let (im, re) = (-TAU * i as f32 / N as f32).sin_cos();
                Bin { re, im }
            })
            .collect();
        Self {
            swaps,
            roots,
            data: vec![Bin::ZERO; N].into_boxed_slice(),
        }
    }
    pub(super) fn transform(&mut self) {
        for &(i, j) in &self.swaps {
            self.data.swap(i, j);
        }
        for level in 1..=N.ilog2() {
            let width = 1 << level;
            for chunk in self.data.chunks_exact_mut(width) {
                let (left, right) = chunk.split_at_mut(width / 2);
                for i in 0..width / 2 {
                    let a = left[i];
                    let b = right[i].times(self.roots[i * (N / width)]);
                    left[i] = Bin {
                        re: a.re + b.re,
                        im: a.im + b.im,
                    };
                    right[i] = Bin {
                        re: a.re - b.re,
                        im: a.im - b.im,
                    };
                }
            }
        }
    }
}
impl Fourier {
    pub(super) fn forward(&mut self, samples: &[f32], into: &mut Spectrum) {
        self.data[..SIZE - samples.len()].fill(Bin::ZERO);
        for (z, &x) in self.data[SIZE - samples.len()..].iter_mut().zip(samples) {
            *z = Bin { re: x, im: 0. };
        }
        self.transform();
        into.copy_from_slice(&self.data[..BINS]);
    }
    pub(super) fn inverse(&mut self, spectrum: &Spectrum) {
        // FFT(conjugate(x)) is the unscaled inverse for real signals.
        self.data[0] = spectrum[0];
        self.data[SIZE / 2] = spectrum[SIZE / 2];
        for (k, z) in spectrum.iter().enumerate().take(SIZE / 2).skip(1) {
            self.data[k] = z.conj();
            self.data[SIZE - k] = *z;
        }
        self.transform();
    }
    pub(super) fn constrain(&mut self, spectrum: &mut Spectrum) {
        self.inverse(spectrum);
        for z in &mut self.data[..BLOCK] {
            z.re /= SIZE as f32;
            z.im = 0.;
        }
        self.data[BLOCK..].fill(Bin::ZERO);
        self.transform();
        spectrum.copy_from_slice(&self.data[..BINS]);
    }
}
