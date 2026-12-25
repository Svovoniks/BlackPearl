use super::{END, FRAME, Frame, RATE, SILENT, Transmit, processing::Processor};
use anyhow::Result;
use opus::{Application, Bitrate, Channels, Encoder, Signal};
use std::collections::VecDeque;

const PRE_ROLL: usize = 15;
const HANGOVER: u8 = 30;

// Convert the device timeline to whole 20 ms frames without accumulating a
// rounding error when the sample rate isn't an integer multiple of 48 kHz.
#[derive(Default)]
pub(crate) struct Framer {
    samples: Vec<f32>,
    previous: Option<f32>,
    phase: u32,
}
impl Framer {
    pub(crate) fn push(&mut self, sample: f32, rate: u32, mut accept: impl FnMut(&Frame)) {
        let sample = if sample.is_finite() {
            sample.clamp(-1., 1.)
        } else {
            0.
        };
        let last = self.previous.replace(sample).unwrap_or(sample);
        self.phase += RATE;
        while self.phase >= rate {
            self.phase -= rate;
            self.samples
                .push(sample + (last - sample) * (self.phase as f32 / RATE as f32));
            if self.samples.len() == FRAME {
                accept(self.samples.as_slice().try_into().unwrap());
                self.samples.clear();
            }
        }
    }
}

pub(crate) struct Capture {
    encoder: Encoder,
    sequence: u16,
    pub(super) processor: Processor,
    previous: VecDeque<Frame>,
    hangover: u8,
    open: bool,
}
impl Capture {
    pub(crate) fn new() -> Result<Self> {
        let mut encoder = Encoder::new(RATE, Channels::Mono, Application::Voip)?;
        encoder.set_bitrate(Bitrate::Bits(32000))?;
        encoder.set_signal(Signal::Voice)?;
        encoder.set_complexity(8)?;
        encoder.set_vbr(true)?;
        encoder.set_inband_fec(true)?;
        encoder.set_packet_loss_perc(10)?;
        Ok(Self {
            encoder,
            sequence: uuid::Uuid::new_v4().as_u128() as u16,
            processor: Default::default(),
            previous: VecDeque::with_capacity(PRE_ROLL),
            hangover: 0,
            open: false,
        })
    }

    pub(crate) fn process_echo(
        &mut self,
        echo: &mut super::Echo,
        frame: &mut Frame,
        mode: super::Processing,
    ) {
        echo.process(frame, mode, &mut self.processor);
    }

    fn send(&mut self, frame: &Frame, flags: u8, sink: &mut impl FnMut(&[u8])) {
        let mut packet = [0; 605];
        packet[0] = 1;
        packet[2..4].copy_from_slice(&self.sequence.to_le_bytes());
        packet[4] = flags;
        if let Ok(n) = self.encoder.encode_float(frame, &mut packet[5..]) {
            self.sequence = self.sequence.wrapping_add(1);
            sink(&packet[..5 + n]);
        }
    }

    pub(super) fn reset(&mut self, mut sink: impl FnMut(&[u8])) {
        if self.open {
            self.send(&[0.; FRAME], END, &mut sink);
        }
        self.previous.clear();
        self.open = false;
        self.hangover = 0;
        self.processor.reset();
    }

    // The local settings test consumes the exact same encoded packets.
    pub(crate) fn frame(
        &mut self,
        mut samples: Frame,
        state: Transmit,
        mut sink: impl FnMut(&[u8]),
    ) -> (bool, f32) {
        if !state.enabled() {
            self.reset(sink);
            return (false, 0.);
        }
        let (speech, level) = self.processor.process(&mut samples, state.mode);
        self.hangover = if state.ptt || speech {
            HANGOVER
        } else {
            self.hangover.saturating_sub(1)
        };
        if !self.open && (self.hangover != 0 || state.always) {
            if speech && !state.ptt {
                self.processor
                    .restore_onset(&mut self.previous, &mut samples);
            }
            self.open = true;
            let _ = self.encoder.reset_state();
            while let Some(early) = self.previous.pop_front() {
                self.send(&early, 0, &mut sink);
            }
        }
        if self.open {
            let flags = if self.hangover != 0 {
                0
            } else if state.always {
                SILENT
            } else {
                self.open = false;
                END
            };
            self.send(&samples, flags, &mut sink);
        } else {
            if self.previous.len() == PRE_ROLL {
                self.previous.pop_front();
            }
            self.previous.push_back(samples);
        }
        (speech, level)
    }
}
