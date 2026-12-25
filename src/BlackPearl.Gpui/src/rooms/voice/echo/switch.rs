//! WebRTC AEC3 removes more echo than early guesses from the acoustic
//! filter, but it can suppress the speaker's own voice. Use it only for
//! a loud, confirmed echo that subtraction cannot yet handle.
use super::super::processing::Processor;
use super::{FRAME, Frame, apm::Apm, presence::Presence};

// AEC3 band splitting adds 238 samples. Align both other paths with it so
// a 20 ms crossfade between sources never skips or repeats a syllable.
const LATENCY: usize = 238;
fn align(mut input: Frame, tail: &mut [f32; LATENCY]) -> Frame {
    input.rotate_right(LATENCY);
    input[..LATENCY].swap_with_slice(tail);
    input
}
#[derive(Clone, Copy, PartialEq, Debug, Default)]
enum Source {
    #[default]
    Direct,
    Cancelled,
    Subtracted,
}
#[derive(Default)]
struct Selection {
    source: Source,
    loud: bool,
    found: bool,
    used: bool,
}
impl Selection {
    fn pick(&mut self, echo: Option<f32>, speech: Option<f32>, reduction: f32) -> Source {
        let relative = echo.zip(speech).map(|(e, s)| e - s);
        self.loud =
            echo.is_some() && relative.is_none_or(|r| r > if self.loud { -23. } else { -20. });
        let threshold = if self.source == Source::Subtracted {
            -17.
        } else {
            -20.
        };
        if reduction >= 3. && relative.is_some_and(|r| r - reduction < threshold) {
            Source::Subtracted
        } else if self.loud {
            Source::Cancelled
        } else {
            Source::Direct
        }
    }
}

pub(super) struct Native {
    engine: Apm,
    pub presence: Presence,
    direct: [f32; LATENCY],
    subtracted: [f32; LATENCY],
    selection: Selection,
}
impl Native {
    pub fn open(remembered: Option<bool>) -> Option<Box<Self>> {
        let exe = std::env::current_exe().ok()?;
        let presence = Presence::new(remembered);
        Some(Box::new(Self {
            engine: Apm::open(exe.parent()?)?,
            presence,
            direct: [0.; LATENCY],
            subtracted: [0.; LATENCY],
            selection: Selection::default(),
        }))
    }
    pub fn render(&mut self, played: &Frame) -> Option<()> {
        self.presence.render(played);
        self.engine.render(played)
    }
    pub fn process(
        &mut self,
        input: Frame,
        subtracted: Frame,
        reduction: f32,
        processor: &mut Processor,
    ) -> Option<Frame> {
        let echo = self.presence.capture(&input);
        let direct = align(input, &mut self.direct);
        let learned = align(subtracted, &mut self.subtracted);
        let cancelled = self.engine.capture(&input)?;
        let select = &mut self.selection;
        let present = self.presence.remembered == Some(true);
        if present && !select.found {
            processor.recheck_level(true);
        }
        select.found = present;
        // Start with AEC3 if the last session found leaking speakers.
        // Once measured, the actual level decides which path to use.
        let target = if present && echo.is_none() {
            select.loud = true;
            Source::Cancelled
        } else {
            select.pick(echo, processor.learned().map(|pair| pair.0), reduction)
        };
        if target == Source::Subtracted && !select.used {
            processor.recheck_level(false);
            select.used = true;
        }
        let pick = |which| match which {
            Source::Direct => &direct,
            Source::Cancelled => &cancelled,
            Source::Subtracted => &learned,
        };
        let to = pick(target);
        if target == select.source {
            return Some(*to);
        }
        let from = pick(select.source);
        select.source = target;
        Some(std::array::from_fn(|i| {
            let share = (i + 1) as f32 / FRAME as f32;
            from[i] + share * (to[i] - from[i])
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn latency_continues_across_packets() {
        let mut tail = [0.; LATENCY];
        let frame = std::array::from_fn(|i| (i + 1) as f32);
        let first = align(frame, &mut tail);
        let second = align([0.; FRAME], &mut tail);
        assert_eq!(first[..LATENCY], [0.; LATENCY]);
        assert_eq!(first[LATENCY..], frame[..FRAME - LATENCY]);
        assert_eq!(second[..LATENCY], frame[FRAME - LATENCY..]);
        assert_eq!(second[LATENCY..], [0.; FRAME - LATENCY]);
    }
    #[test]
    fn fallback_requires_measured_echo_and_yields_to_a_working_subtractor() {
        use Source::*;
        let mut s = Selection::default();
        assert_eq!(s.pick(None, None, 0.), Direct);
        assert_eq!(s.pick(Some(-40.), None, 0.), Cancelled);
        assert_eq!(s.pick(Some(-49.), Some(-27.), 0.), Cancelled);
        assert_eq!(s.pick(Some(-51.), Some(-27.), 0.), Direct);
        assert_eq!(s.pick(Some(-49.), Some(-27.), 0.), Direct);
        assert_eq!(s.pick(Some(-34.), Some(-27.), 12.), Cancelled);
        assert_eq!(s.pick(Some(-34.), Some(-27.), 15.), Subtracted);
        s.source = Subtracted;
        assert_eq!(s.pick(Some(-34.), Some(-27.), 12.), Subtracted);
        assert_eq!(s.pick(Some(-34.), Some(-27.), 9.), Cancelled);
    }
    #[test]
    fn staged_fallback_handles_a_confirmed_echo_until_voice_level_is_known() {
        let exe = std::env::current_exe().unwrap();
        if !exe
            .parent()
            .unwrap()
            .join(libloading::library_filename("webrtc-apm"))
            .is_file()
        {
            return;
        }
        let mut native = Native::open(None).unwrap();
        let mut processor = Processor::default();
        let mut seed = 97160_u32;
        let mut history = std::collections::VecDeque::from([[0.; FRAME]; 3]);
        let mut input = 0.;
        let mut output = 0.;
        for n in 0..250 {
            let reference = std::array::from_fn(|_| {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                (seed as f32 / u32::MAX as f32 - 0.5) * 0.45
            });
            native.render(&reference).unwrap();
            history.push_back(reference);
            let mic = history.pop_front().unwrap().map(|x| x * 0.3);
            let cleaned = native
                .process(mic, [0.; FRAME], 40., &mut processor)
                .unwrap();
            if n < 24 {
                assert_eq!(native.selection.source, Source::Direct);
            }
            if n >= 200 {
                assert_eq!(native.selection.source, Source::Cancelled);
                input += super::super::power(&mic);
                output += super::super::power(&cleaned);
            }
        }
        let db = 10. * (input / output.max(1e-16)).log10();
        assert!(db > 12., "AEC3 only reduced the echo by {db:.1} dB");
        let calibration =
            super::super::super::processing::Calibration::load("Mic".into(), "-28.0;30.0;Mic");
        processor.restore(&calibration);
        native
            .process([0.; FRAME], [0.; FRAME], 40., &mut processor)
            .unwrap();
        assert_eq!(native.selection.source, Source::Subtracted);
        assert_eq!(processor.learned(), Some((-28., 30.)));
    }
}
