//! Silero VAD 6. The detector before gain learns the microphone level and
//! guides noise removal. The second detector hears the actual cleaned audio
//! and decides when to send the queued 300 ms of Opus pre-roll.
use super::super::Block;
use super::{Filter, power};
use crate::onnx::{Session, Tensor};

const CONTEXT: usize = 64;
const CHUNK: usize = 512;
const STATE: usize = 2 * 128;

fn infer(
    engine: &mut Session,
    samples: &mut [f32; CONTEXT + CHUNK],
    state: &mut [f32; STATE],
) -> Option<f32> {
    let mut probability = [0.];
    let mut next = [0.; STATE];
    engine.run(
        [
            Tensor::Floats(c"input", samples, &[1, (CONTEXT + CHUNK) as i64]),
            Tensor::Floats(c"state", state, &[2, 1, 128]),
            Tensor::Integers(c"sr", &mut [16000], &[]),
        ],
        [
            Tensor::Floats(c"output", &mut probability, &[1, 1]),
            Tensor::Floats(c"stateN", &mut next, &[2, 1, 128]),
        ],
    )?;
    let score = probability[0];
    if !score.is_finite() || next.iter().any(|x| !x.is_finite()) {
        return None;
    }
    *state = next;
    Some(score.clamp(0., 1.))
}

struct Channel {
    low: Filter,
    lower: Filter,
    samples: [f32; CONTEXT + CHUNK],
    state: [f32; STATE],
    filled: usize,
    phase: usize,
    probability: f32,
}

impl Channel {
    fn new() -> Self {
        Self {
            low: Filter::new(7000., false),
            lower: Filter::new(7000., false),
            samples: [0.; CONTEXT + CHUNK],
            state: [0.; STATE],
            filled: 0,
            phase: 0,
            probability: 0.,
        }
    }
    fn write(&mut self, engine: &mut Session, input: &Block) -> Option<bool> {
        let mut changed = false;
        for &x in input {
            let sample = self.lower.run(self.low.run(x));
            // Fourth-order anti-alias filter before 48 -> 16 kHz decimation.
            self.phase += 1;
            if self.phase != 3 {
                continue;
            }
            self.phase = 0;
            self.samples[CONTEXT + self.filled] = sample;
            self.filled += 1;
            if self.filled == CHUNK {
                self.probability = infer(engine, &mut self.samples, &mut self.state)?;
                self.samples.copy_within(CHUNK.., 0);
                self.filled = 0;
                changed = true;
            }
        }
        Some(changed)
    }
    fn fresh_channel(&self) -> Self {
        // Reset to the precomputed one second of silence, including the
        // partial chunk, with no prior microphone audio or recurrent state.
        Self {
            state: self.state,
            probability: self.probability,
            filled: self.filled,
            ..Self::new()
        }
    }
}

#[derive(Default)]
struct Decision(u8);
impl Decision {
    fn speaking(&self) -> bool {
        self.0 == 2
    }
    fn next(&mut self, probability: f32, may_start: bool) {
        let active = if self.speaking() {
            probability >= 0.35
        } else {
            may_start && probability >= 0.5
        };
        self.0 = if active { (self.0 + 1).min(2) } else { 0 };
    }
}

#[derive(Default)]
struct Energy {
    raw: f32,
    clean: f32,
    blocks: usize,
}
impl Energy {
    fn add(&mut self, raw: &Block, clean: &Block) {
        self.raw += power(raw);
        self.clean += power(clean);
        self.blocks += 1;
    }
    fn may_start(&self, known_level: bool, heard: f32) -> bool {
        // A knock that was nearly erased can still look like a word. Require
        // both 32 ms chunks to retain all but 9 dB. Once gain has settled,
        // require at least -36 dBFS. Before then both detectors must agree.
        let kept = 10. * ((self.raw + 1e-12) / (self.clean + 1e-12)).log10() <= 9.;
        kept && if known_level {
            10. * (self.clean / self.blocks as f32 + 1e-12).log10() >= -36.
        } else {
            heard >= 0.5
        }
    }
}

pub(super) struct Speech {
    engine: Session,
    settled: Channel,
    heard: Channel,
    cleaned: Option<Channel>,
    fresh: bool,
    decision: Decision,
    measured: Energy,
}
impl Speech {
    pub fn open(clean: bool) -> Option<Box<Self>> {
        let exe = std::env::current_exe().ok()?;
        let model = std::fs::read(exe.parent()?.join("Models/silero_vad.onnx")).ok()?;
        let mut engine = Session::open(&model)?;
        let mut settled = Channel::new();
        for _ in 0..100 {
            settled.write(&mut engine, &[0.; super::super::BLOCK])?;
        }
        Some(Box::new(Self {
            engine,
            heard: settled.fresh_channel(),
            cleaned: clean.then(|| settled.fresh_channel()),
            settled,
            fresh: false,
            decision: Decision::default(),
            measured: Energy::default(),
        }))
    }
    pub fn reset(&mut self, clean: bool) {
        self.heard = self.settled.fresh_channel();
        self.cleaned = clean.then(|| self.settled.fresh_channel());
        self.fresh = false;
        self.decision = Decision::default();
        self.measured = Energy::default();
    }
    pub fn hear(&mut self, block: &Block) -> Option<f32> {
        self.fresh = self.heard.write(&mut self.engine, block)?;
        Some(self.heard.probability)
    }
    pub fn decide(
        &mut self,
        out: &Block,
        raw: Option<&Block>,
        rescued: bool,
        known_level: bool,
    ) -> bool {
        let mut new = self.fresh;
        let mut score = self.heard.probability;
        let mut may_start = true;
        if let (Some(after), Some(raw)) = (&mut self.cleaned, raw) {
            self.measured.add(raw, out);
            if let Some(changed) = after.write(&mut self.engine, out) {
                new = changed;
                score = after.probability;
                if new {
                    may_start = self.measured.may_start(known_level, self.heard.probability);
                }
            } else {
                // If the second pass fails, the raw detector can continue.
                self.cleaned = None;
            }
        }
        if new {
            self.measured = Energy::default();
            self.decision
                .next(if rescued { 1. } else { score }, may_start);
        }
        self.decision.speaking()
    }
}

#[cfg(test)]
mod tests {
    use super::super::super::BLOCK;
    use super::*;

    #[test]
    fn starts_on_two_eligible_chunks_and_keeps_speech_until_below_stop() {
        let mut gate = Decision::default();
        for (probability, may_start, speaking) in [
            (0.8, true, false),
            (1., false, false),
            (0.6, true, false),
            (0.5, true, true),
            (0.35, false, true),
            (0.34, true, false),
        ] {
            gate.next(probability, may_start);
            assert_eq!(gate.speaking(), speaking);
        }
    }

    #[test]
    fn quiet_microphone_must_agree_before_calibration_and_rejects_knocks() {
        let mut power = Energy::default();
        power.add(&[0.01; BLOCK], &[0.01; BLOCK]);
        assert!(!power.may_start(true, 1.));
        assert!(!power.may_start(false, 0.49));
        assert!(power.may_start(false, 0.5));
        power.add(&[0.05; BLOCK], &[0.05; BLOCK]);
        assert!(power.may_start(true, 0.));
        power.add(&[0.5; BLOCK], &[0.03; BLOCK]);
        assert!(!power.may_start(false, 1.));
        assert!(!power.may_start(true, 1.));
    }

    fn staged() -> bool {
        let exe = std::env::current_exe().unwrap();
        let dir = exe.parent().unwrap();
        dir.join("Models/silero_vad.onnx").is_file()
            && dir
                .join(libloading::library_filename("onnxruntime"))
                .is_file()
    }

    #[test]
    fn staged_silero_retains_the_context_and_discards_prior_audio_on_reset() {
        if !staged() {
            return;
        }
        let mut detector = Speech::open(true).expect("load Silero VAD 6");
        assert_eq!(detector.heard.filled, 128);
        let settled = detector.heard.state;
        for n in 0..32 {
            let mut block = [0.; BLOCK];
            if n == 5 {
                block[80] = 0.5;
            }
            let score = detector.hear(&block).unwrap();
            assert!((0.0..=1.).contains(&score));
            assert!(!detector.decide(&block, Some(&block), false, false));
            if detector.fresh {
                assert_eq!(
                    detector.heard.samples[..CONTEXT],
                    detector.heard.samples[CHUNK..]
                );
            }
        }
        assert_eq!(detector.heard.filled, 128);
        assert_ne!(detector.heard.state, settled);
        detector.reset(true);
        assert_eq!(detector.heard.state, settled);
        assert_eq!(detector.cleaned.as_ref().unwrap().state, settled);
        assert_eq!(detector.heard.samples, [0.; CONTEXT + CHUNK]);
    }
}
