//! SoundFlow WebRTC APM 1.4.0. Feed render and capture on the DSP worker
//! in 10 ms mono blocks. AEC3 measures the actual device delay itself.
use super::super::{BLOCK, Block, Frame, RATE};
use libloading::{Library, library_filename};
use std::{ffi::c_void, path::Path, ptr::NonNull};

type Ptr = *mut c_void;
type Create = unsafe extern "C" fn() -> Ptr;
type Destroy = unsafe extern "C" fn(Ptr);
type Set = unsafe extern "C" fn(Ptr, i32);
type Pair = unsafe extern "C" fn(Ptr, i32, i32);
type Pipeline = unsafe extern "C" fn(Ptr, i32, i32, i32, i32);
type Process = unsafe extern "C" fn(Ptr, *const *const f32, Ptr, Ptr, *const *mut f32) -> i32;

struct Handle(NonNull<c_void>, Destroy);
impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: One matching destructor per successful construction.
        unsafe { (self.1)(self.0.as_ptr()) };
    }
}

pub(super) struct Apm {
    engine: Handle,
    stream: Handle,
    delay: Set,
    capture: Process,
    render: Process,
    _lib: Library,
}

// SAFETY: Each APM and its stream have one owner, called serially on the
// processing thread. No raw channel pointer outlives a call.
unsafe impl Send for Apm {}

impl Apm {
    pub fn open(dir: &Path) -> Option<Self> {
        let path = dir.join(library_filename("webrtc-apm"));
        if !path.is_absolute() || !path.is_file() {
            return None;
        }
        // SAFETY: Signatures match VoiceProcessing.WebRtcApm. Resolve each
        // destructor before creating its handle. The library drops last.
        unsafe {
            let lib = Library::new(path).ok()?;
            let create = *lib.get::<Create>(b"webrtc_apm_create").ok()?;
            let free = *lib.get::<Destroy>(b"webrtc_apm_destroy").ok()?;
            let engine = Handle(NonNull::new(create())?, free);
            let apm = engine.0.as_ptr();
            {
                let create = *lib.get::<Create>(b"webrtc_apm_config_create").ok()?;
                let free = *lib.get::<Destroy>(b"webrtc_apm_config_destroy").ok()?;
                let config = Handle(NonNull::new(create())?, free);
                let cfg = config.0.as_ptr();
                lib.get::<Pair>(b"webrtc_apm_config_set_noise_suppression")
                    .ok()?(cfg, 0, 0);
                lib.get::<Pipeline>(b"webrtc_apm_config_set_pipeline")
                    .ok()?(cfg, RATE as i32, 0, 0, 0);
                lib.get::<Pair>(b"webrtc_apm_config_set_echo_canceller")
                    .ok()?(cfg, 1, 0);
                lib.get::<Set>(b"webrtc_apm_config_set_high_pass_filter")
                    .ok()?(cfg, 1);
                let apply = *lib
                    .get::<unsafe extern "C" fn(Ptr, Ptr) -> i32>(b"webrtc_apm_apply_config")
                    .ok()?;
                if apply(apm, cfg) != 0 {
                    return None;
                }
            }
            let initialize = *lib
                .get::<unsafe extern "C" fn(Ptr) -> i32>(b"webrtc_apm_initialize")
                .ok()?;
            if initialize(apm) != 0 {
                return None;
            }
            let create = *lib
                .get::<unsafe extern "C" fn(i32, usize) -> Ptr>(b"webrtc_apm_stream_config_create")
                .ok()?;
            let free = *lib
                .get::<Destroy>(b"webrtc_apm_stream_config_destroy")
                .ok()?;
            let stream = Handle(NonNull::new(create(RATE as i32, 1))?, free);
            Some(Self {
                engine,
                stream,
                delay: *lib.get(b"webrtc_apm_set_stream_delay_ms").ok()?,
                capture: *lib.get(b"webrtc_apm_process_stream").ok()?,
                render: *lib.get(b"webrtc_apm_process_reverse_stream").ok()?,
                _lib: lib,
            })
        }
    }
    fn run(&mut self, block: &Block, capture: bool) -> Option<Block> {
        let apm = self.engine.0.as_ptr();
        let stream = self.stream.0.as_ptr();
        let mut out = [0.; BLOCK];
        // SAFETY: Both channel arrays have one pointer to a distinct 480
        // sample buffer as required by the mono 48 kHz stream descriptor.
        let status = unsafe {
            let process = if capture {
                (self.delay)(apm, 50);
                self.capture
            } else {
                self.render
            };
            process(apm, &block.as_ptr(), stream, stream, &out.as_mut_ptr())
        };
        (status == 0 && out.iter().all(|s| s.is_finite())).then_some(out)
    }
    pub fn render(&mut self, samples: &Frame) -> Option<()> {
        for input in samples.as_chunks::<BLOCK>().0 {
            self.run(input, false)?;
        }
        Some(())
    }
    pub fn capture(&mut self, samples: &Frame) -> Option<Frame> {
        let mut out = [0.; super::FRAME];
        for (src, dst) in samples
            .as_chunks::<BLOCK>()
            .0
            .iter()
            .zip(out.as_chunks_mut::<BLOCK>().0)
        {
            *dst = self.run(src, true)?;
        }
        Some(out)
    }
}

#[cfg(test)]
mod tests {
    use super::super::power;
    use super::*;
    #[test]
    fn rejects_missing_library() {
        assert!(Apm::open(tempfile::tempdir().unwrap().path()).is_none());
    }
    #[test]
    fn staged_aec3_suppresses_a_delayed_reference() {
        let exe = std::env::current_exe().unwrap();
        let dir = exe.parent().unwrap();
        if !dir.join(library_filename("webrtc-apm")).is_file() {
            return;
        }
        let mut apm = Apm::open(dir).expect("load AEC3");
        let mut seed = 0xC0FFEE_u32;
        let mut history = std::collections::VecDeque::from([[0.; super::super::FRAME]; 3]);
        let (mut before, mut after) = (0., 0.);
        for n in 0..250 {
            let played = std::array::from_fn(|_| {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                (seed as f32 / u32::MAX as f32 - 0.5) * 0.45
            });
            apm.render(&played).unwrap();
            history.push_back(played);
            let mic = history.pop_front().unwrap().map(|x| x * 0.3);
            let clean = apm.capture(&mic).unwrap();
            if n >= 200 {
                before += power(&mic);
                after += power(&clean);
            }
        }
        let db = 10. * (before / after.max(1e-16)).log10();
        println!("AEC3 reduced delayed synthetic playback by {db:.1} dB");
        assert!(db > 12.);
    }
}
