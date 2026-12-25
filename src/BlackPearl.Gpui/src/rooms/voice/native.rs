//! Optional denoisers packaged beside BlackPearl. Check the ABI and block
//! length before handing either library a microphone buffer.
use super::{BLOCK, Block};
use libloading::{Library, library_filename};
use std::{ffi::c_void, path::Path, ptr::NonNull};

type Destroy = unsafe extern "C" fn(*mut c_void);
type Measure = unsafe extern "C" fn(*const c_void) -> usize;

enum Process {
    Deep(unsafe extern "C" fn(*mut c_void, *const f32, *mut f32) -> i32),
    Light(unsafe extern "C" fn(*mut c_void, *mut f32, *const f32) -> f32),
}

pub(super) struct Backend {
    process: Process,
    free: Destroy,
    state: NonNull<c_void>,
    pub delay: usize,
    _library: Library,
}

// SAFETY: Both APIs have independent, caller-owned instances with no thread
// affinity. Ownership may move to the DSP worker, and use always requires
// exclusive access. The frame pointers are valid only during the call.
unsafe impl Send for Backend {}

impl Drop for Backend {
    fn drop(&mut self) {
        // SAFETY: This is the constructor's matching destructor. No call can
        // still be in flight and _library stays loaded until after Drop.
        unsafe { (self.free)(self.state.as_ptr()) };
    }
}

impl Backend {
    pub fn open(dir: &Path, deep: bool) -> Option<Self> {
        let name = if deep { "deepfilter" } else { "rnnoise" };
        let path = dir.join(library_filename(name));
        if !path.is_absolute() || !path.is_file() {
            return None;
        }
        // SAFETY: Only load the packaged library by absolute path. Signatures
        // are from src/native/deepfilter/src/lib.rs and rnnoise.h (0.2).
        // Copy every symbol before creating the state so lookup errors never
        // leak an instance. Backend owns the handle for all pointer lifetimes.
        let mut backend = unsafe {
            let lib = Library::new(path).ok()?;
            if deep {
                let create = *lib
                    .get::<unsafe extern "C" fn(f32) -> *mut c_void>(b"wr_df_create")
                    .ok()?;
                let size = *lib.get::<Measure>(b"wr_df_frame_length").ok()?;
                let delay = *lib.get::<Measure>(b"wr_df_delay").ok()?;
                let process = Process::Deep(*lib.get(b"wr_df_process").ok()?);
                let free = *lib.get(b"wr_df_free").ok()?;
                let state = NonNull::new(create(100.))?;
                let result = Self {
                    process,
                    free,
                    state,
                    delay: delay(state.as_ptr()),
                    _library: lib,
                };
                if size(state.as_ptr()) != BLOCK || result.delay > 20 * BLOCK {
                    return None;
                }
                result
            } else {
                let size = *lib
                    .get::<unsafe extern "C" fn() -> i32>(b"rnnoise_get_frame_size")
                    .ok()?;
                if size() != BLOCK as i32 {
                    return None;
                }
                let create = *lib
                    .get::<unsafe extern "C" fn(*mut c_void) -> *mut c_void>(b"rnnoise_create")
                    .ok()?;
                let process = Process::Light(*lib.get(b"rnnoise_process_frame").ok()?);
                let free = *lib.get(b"rnnoise_destroy").ok()?;
                let state = NonNull::new(create(std::ptr::null_mut()))?;
                Self {
                    process,
                    free,
                    state,
                    delay: 2 * BLOCK,
                    _library: lib,
                }
            }
        };
        // Give the noise estimate a second of silence before the first word.
        for _ in 0..100 {
            backend.run(&[0.; BLOCK], &mut [0.; BLOCK])?;
        }
        Some(backend)
    }
    pub fn run(&mut self, input: &Block, output: &mut Block) -> Option<f32> {
        let state = self.state.as_ptr();
        // SAFETY: Both disjoint arrays are the exact frame length checked on
        // open, and no other thread can access this instance.
        let voice = unsafe {
            match self.process {
                Process::Deep(process) => {
                    if process(state, input.as_ptr(), output.as_mut_ptr()) != 0 {
                        return None;
                    }
                    0.
                }
                Process::Light(process) => {
                    let scaled = input.map(|x| x * 32768.);
                    let voice = process(state, output.as_mut_ptr(), scaled.as_ptr());
                    for x in output.iter_mut() {
                        *x /= 32768.;
                    }
                    voice
                }
            }
        };
        if !voice.is_finite() || output.iter().any(|x| !x.is_finite()) {
            return None;
        }
        Some(voice.clamp(0., 1.))
    }
}

use super::{
    Frame, Processing,
    guard::{Guard, Hum, Onset},
};
use std::time::Instant;

#[derive(Default)]
struct Delay {
    samples: Vec<f32>,
    index: usize,
}
impl Delay {
    fn align(&mut self, input: &Block, delay: usize) -> Block {
        if self.samples.len() != delay {
            self.samples = vec![0.; delay];
            self.index = 0;
        }
        let mut result = *input;
        if delay != 0 {
            for sample in &mut result {
                std::mem::swap(sample, &mut self.samples[self.index]);
                self.index = (self.index + 1) % delay;
            }
        }
        result
    }
}
#[derive(Default)]
struct Timing {
    blocks: u64,
    elapsed: f32,
}
impl Timing {
    fn too_slow(&mut self, ms: f32) -> bool {
        self.blocks += 1;
        self.elapsed = self.elapsed * 0.99 + 0.01 * ms;
        self.blocks >= 300 && self.elapsed >= 4.
    }
}

pub(super) struct Denoisers {
    deep: Option<Backend>,
    light: Option<Backend>,
    raw_delay: Delay,
    light_delay: Delay,
    guard: Guard,
    pub onset: Onset,
    hum: Hum,
    timing: Timing,
}
impl Denoisers {
    pub fn open(mode: Processing) -> Option<Box<Self>> {
        if mode == Processing::Off {
            return None;
        }
        let exe = std::env::current_exe().ok()?;
        let dir = exe.parent()?;
        let deep = if mode == Processing::Standard {
            Backend::open(dir, true)
        } else {
            None
        };
        let light = Backend::open(dir, false);
        if deep.is_none() && light.is_none() {
            return None;
        }
        Some(Box::new(Self {
            deep,
            light,
            raw_delay: Delay::default(),
            light_delay: Delay::default(),
            guard: Guard::default(),
            onset: Onset::default(),
            hum: Hum::default(),
            timing: Timing::default(),
        }))
    }
    pub fn process(&mut self, frame: &mut Frame, voiced: bool, gain_db: f32) -> Option<bool> {
        let mut rescued = false;
        for block in frame.as_chunks_mut::<BLOCK>().0 {
            let mut light = [0.; BLOCK];
            let mut voice = 0.;
            if let Some(engine) = &mut self.light {
                if let Some(score) = engine.run(block, &mut light) {
                    voice = score;
                } else {
                    self.light = None;
                }
            }
            let mut clean = [0.; BLOCK];
            let mut other = None;
            let mut delay = None;
            if let Some(engine) = &mut self.deep {
                let start = Instant::now();
                let ok = engine.run(block, &mut clean).is_some();
                if ok {
                    delay = Some(engine.delay);
                    if let Some(light_engine) = &self.light
                        && engine.delay >= light_engine.delay
                    {
                        other = Some(
                            self.light_delay
                                .align(&light, engine.delay - light_engine.delay),
                        );
                    }
                }
                if !ok || self.timing.too_slow(start.elapsed().as_secs_f32() * 1000.) {
                    // Keep RNNoise running in parallel. It is already warm
                    // when the slower model can't keep up with capture.
                    self.deep = None;
                }
            }
            let delay = if let Some(delay) = delay {
                delay
            } else {
                clean = light;
                self.light.as_ref()?.delay
            };
            let raw = self.raw_delay.align(block, delay);
            let hum = self.hum.check(block, voice);
            let probability = if voiced { 1. } else { voice };
            rescued |=
                self.guard
                    .process(&raw, &mut clean, other.as_ref(), probability, gain_db, hum);
            self.onset.add(&raw, &clean);
            let peak = clean.iter().map(|x| x.abs()).fold(0., f32::max);
            let limit = 0.95 / peak.max(0.95);
            for (sample, x) in block.iter_mut().zip(clean) {
                *sample = x * limit;
            }
        }
        Some(rescued)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_delay_alignment_and_sustained_timing_budget() {
        let mut delay = Delay::default();
        let one = [1.; BLOCK];
        let two = [2.; BLOCK];
        assert_eq!(delay.align(&one, BLOCK + 2), [0.; BLOCK]);
        let second = delay.align(&two, BLOCK + 2);
        assert_eq!(second[..2], [0.; 2]);
        assert_eq!(second[2..], [1.; BLOCK - 2]);
        assert_eq!(delay.align(&two, 0), two);
        let mut timing = Timing::default();
        assert!(!timing.too_slow(100.));
        for _ in 0..1000 {
            assert!(!timing.too_slow(1.));
        }
        let mut timing = Timing::default();
        for _ in 0..299 {
            assert!(!timing.too_slow(5.));
        }
        assert!(timing.too_slow(5.));
    }

    #[test]
    fn missing_native_libraries_allow_portable_processing() {
        let dir = tempfile::tempdir().unwrap();
        assert!(Backend::open(dir.path(), true).is_none());
        assert!(Backend::open(dir.path(), false).is_none());
    }

    // This same test runs on bare developer builds and with the test binary
    // copied next to the packaged libraries. Exercise each staged artifact.
    #[test]
    fn staged_native_models_attenuate_stationary_noise() {
        let exe = std::env::current_exe().unwrap();
        let dir = exe.parent().unwrap();
        for (deep, name) in [(false, "rnnoise"), (true, "deepfilter")] {
            if !dir.join(library_filename(name)).is_file() {
                continue;
            }
            let mut engine = Backend::open(dir, deep).expect("load bundled voice model");
            let mut seed = 49260_u32;
            let mut heard = 0.;
            let mut left = 0.;
            for n in 0..200 {
                let input = std::array::from_fn(|_| {
                    seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                    (seed as f32 / u32::MAX as f32 - 0.5) * 0.03
                });
                let mut output = [0.; BLOCK];
                let probability = engine.run(&input, &mut output).unwrap();
                assert!((0.0..=1.).contains(&probability));
                if n >= 100 {
                    heard += super::super::processing::power(&input);
                    left += super::super::processing::power(&output);
                }
            }
            let db = 10. * (heard / left.max(1e-16)).log10();
            println!("{name} reduced synthetic noise by {db:.1} dB");
            assert!(db > 6., "{name} left too much steady noise");
        }
    }
}
