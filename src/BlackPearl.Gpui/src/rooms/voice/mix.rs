use super::{END, FRAME, Frame, RATE, SILENT, Shared, processing::power};
use opus::{Channels, Decoder};
use std::{collections::HashMap, sync::atomic::Ordering};

const CAPACITY: usize = 64;
struct Packet {
    data: Vec<u8>,
    end: bool,
}

// A separate playout clock for each speaker. Sequence numbers wrap at
// 65536. Hold 60–200 ms before a new spurt, permit the initial pre-roll
// burst and recover short gaps with Opus FEC or packet loss concealment.
struct Speaker {
    decoder: Decoder,
    packets: [Option<Packet>; CAPACITY],
    buffered: usize,
    next: u16,
    newest: u16,
    started: u64,
    last: u64,
    playing: bool,
    missed: u8,
    late: u8,
    target: usize,
    jitter: f32,
    opening: bool,
    played: Option<u16>,
}
impl Speaker {
    fn new() -> Option<Self> {
        Some(Self {
            decoder: Decoder::new(RATE, Channels::Mono).ok()?,
            packets: std::array::from_fn(|_| None),
            buffered: 0,
            next: 0,
            newest: 0,
            started: 0,
            last: 0,
            playing: false,
            missed: 0,
            late: 0,
            target: 3,
            jitter: 0.,
            opening: false,
            played: None,
        })
    }
    fn push(&mut self, seq: u16, packet: Packet, now: u64) -> bool {
        let delta = seq.wrapping_sub(self.next) as i16;
        let mut reset =
            self.last == 0 || now.saturating_sub(self.last) > 1000 || delta >= CAPACITY as i16;
        if delta < 0 && !reset {
            if self.playing
                || self.buffered == 0
                || self.newest.wrapping_sub(seq) as usize >= CAPACITY
                || self.played.is_some_and(|p| seq.wrapping_sub(p) as i16 <= 0)
            {
                self.late += 1;
                if self.late < 8 {
                    return false;
                }
                reset = true;
            } else {
                self.next = seq;
            }
        }
        self.late = 0;
        if reset {
            self.packets.fill_with(|| None);
            self.buffered = 0;
            self.playing = false;
            self.played = None;
            let _ = self.decoder.reset_state();
        }
        let index = seq as usize % CAPACITY;
        if self.packets[index].is_some() {
            return false;
        }
        if !self.playing && self.buffered == 0 {
            self.next = seq;
            self.newest = seq;
            self.started = now;
            self.opening = false;
            self.target = ((self.jitter / 8.).ceil() as usize + 2).clamp(3, 10);
        } else if seq.wrapping_sub(self.newest) as i16 > 0 {
            if now - self.started > 100 {
                let deviation =
                    (now - self.last) as f32 - 20. * seq.wrapping_sub(self.newest) as f32;
                self.jitter += (deviation.abs() - self.jitter) / 16.;
            }
            self.newest = seq;
        }
        self.last = now;
        self.buffered += 1;
        if self.buffered > self.target + 8 && now - self.started <= 100 {
            self.opening = true;
        }
        if self.buffered >= self.target || packet.end {
            self.playing = true;
        }
        self.packets[index] = Some(packet);
        true
    }

    fn advance(&mut self) {
        self.played = Some(self.next);
        self.next = self.next.wrapping_add(1);
    }

    fn pull(&mut self, audio: &mut Frame, now: u64) -> bool {
        if !self.playing {
            if self.buffered == 0 || now - self.started < self.target as u64 * 20 {
                return false;
            }
            self.playing = true;
        }
        loop {
            if self.buffered <= self.target + 8 {
                self.opening = false;
            }
            if let Some(packet) = self.packets[self.next as usize % CAPACITY].take() {
                self.buffered -= 1;
                self.advance();
                self.missed = 0;
                if !matches!(
                    self.decoder.decode_float(&packet.data, audio, false),
                    Ok(FRAME)
                ) {
                    audio.fill(0.);
                }
                if packet.end {
                    self.playing = false;
                    return true;
                }
                if self.buffered > self.target + 8 + if self.opening { 6 } else { 0 }
                    || self.buffered >= self.target + 4 && power(audio) < 1e-5
                {
                    continue;
                }
                return true;
            }
            let fec = self.packets[self.next.wrapping_add(1) as usize % CAPACITY].as_ref();
            if self.buffered == 0 {
                self.missed += 1;
                if self.missed > 10 {
                    self.playing = false;
                    self.missed = 0;
                    return false;
                }
            }
            let payload = fec.map_or(&[][..], |p| p.data.as_slice());
            if !matches!(
                self.decoder.decode_float(payload, audio, fec.is_some()),
                Ok(FRAME)
            ) {
                audio.fill(0.);
            }
            if self.buffered != 0 {
                self.advance();
            }
            return true;
        }
    }
}

pub(crate) fn chime(notes: &[f32]) -> Vec<f32> {
    let count = RATE as usize / 10;
    (0..count * notes.len())
        .map(|i| {
            let within = (i % count) as f32;
            let envelope = (within / 240.).min(1.) * (-3. * within / count as f32).exp();
            0.12 * envelope
                * (std::f32::consts::TAU * notes[i / count] * i as f32 / RATE as f32).sin()
        })
        .collect()
}

pub(super) struct Mix {
    speakers: HashMap<u8, Speaker>,
    cue: std::vec::IntoIter<f32>,
    frame: Frame,
    index: usize,
    phase: u32,
    last: f32,
}
impl Default for Mix {
    fn default() -> Self {
        Self {
            speakers: Default::default(),
            cue: Vec::new().into_iter(),
            frame: [0.; FRAME],
            index: FRAME,
            phase: 0,
            last: 0.,
        }
    }
}
impl Mix {
    pub fn cue(&mut self, joined: bool) {
        self.cue = chime(&[660., if joined { 880. } else { 440. }]).into_iter();
    }
    pub fn forget(&mut self, slot: u8) {
        self.speakers.remove(&slot);
    }
    pub fn receive(&mut self, slot: u8, bytes: &[u8], shared: &Shared) {
        if slot == 0
            || !(6..=605).contains(&bytes.len())
            || bytes[0] != 1
            || !matches!(opus::packet::get_nb_samples(&bytes[5..], RATE), Ok(FRAME))
        {
            return;
        }
        let seq = u16::from_le_bytes([bytes[2], bytes[3]]);
        let now = shared.now();
        if self.speakers.len() >= 16 {
            self.speakers.retain(|_, s| now - s.last < 60000);
        }
        if self.speakers.len() >= 16 && !self.speakers.contains_key(&slot) {
            return;
        }
        let speaker = match self.speakers.entry(slot) {
            std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
            std::collections::hash_map::Entry::Vacant(e) => {
                let Some(s) = Speaker::new() else {
                    return;
                };
                e.insert(s)
            }
        };
        let packet = Packet {
            data: bytes[5..].to_vec(),
            end: bytes[4] & END != 0,
        };
        if speaker.push(seq, packet, now) && bytes[4] & (SILENT | END) == 0 {
            shared.spoken[slot as usize].store(now, Ordering::Relaxed);
        }
    }
    fn render(&mut self, shared: &Shared) {
        let now = shared.now();
        let volume = shared.volume.load(Ordering::Relaxed) as f32 / 100.;
        self.frame.fill(0.);
        let mut audio = [0.; FRAME];
        for (&slot, speaker) in &mut self.speakers {
            if speaker.pull(&mut audio, now) {
                let gain = volume * shared.gain(slot);
                for (out, x) in self.frame.iter_mut().zip(audio) {
                    *out += gain * x;
                }
            }
        }
        for out in &mut self.frame {
            *out += self.cue.next().unwrap_or(0.) * volume.min(1.);
            if out.abs() > 0.9 {
                *out = out.signum() * (0.9 + 0.1 * ((out.abs() - 0.9) * 10.).tanh());
            }
        }
    }
    pub fn pull(&mut self, rate: u32, shared: &Shared) -> f32 {
        self.phase += RATE;
        while self.phase >= rate {
            self.phase -= rate;
            if self.index == FRAME {
                self.render(shared);
                self.index = 0;
            }
            self.last = self.frame[self.index];
            self.index += 1;
        }
        self.last
    }
}
