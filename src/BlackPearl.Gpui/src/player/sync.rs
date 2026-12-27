//! Small sustained differences in room clocks are corrected by playback rate.
//! Mirror PlaybackRateControl.cs hysteresis instead of seeking on every packet.
use super::*;

struct RateControl {
    candidate: Option<(i64, Instant)>,
    rate: f64,
    tuned: bool,
}
impl Default for RateControl {
    fn default() -> Self {
        Self {
            candidate: None,
            rate: 1.,
            tuned: crate::profile::setting("SYNC_EXPERIMENTAL").as_deref() == Some("1".as_ref()),
        }
    }
}
impl RateControl {
    fn reset(&mut self) {
        self.rate = 1.;
        self.candidate = None;
    }
    fn update(&mut self, drift: i64, now: Instant) {
        let magnitude = drift.unsigned_abs();
        let direction = drift.signum();
        if magnitude < 80 {
            self.reset();
            return;
        }
        if self.tuned {
            self.rate = 1. + (drift as f64 / 4000.).clamp(-0.05, 0.05);
            return;
        }
        if self.rate != 1. {
            if (self.rate - 1.).signum() as i64 == direction {
                return;
            }
            self.reset();
        }
        if magnitude < 200 {
            self.candidate = None;
            return;
        }
        if let Some((candidate, since)) = self.candidate
            && candidate == direction
        {
            if now.saturating_duration_since(since) >= Duration::from_millis(750) {
                self.rate = if direction > 0 { 1.03 } else { 0.97 };
                self.candidate = None;
            }
        } else {
            self.candidate = Some((direction, now));
        }
    }
}

#[derive(Default)]
pub(super) struct RoomClock {
    correction: RateControl,
    sampled: Option<Instant>,
}

impl RoomClock {
    pub(super) fn elapsed_ms(&self) -> i64 {
        self.sampled
            .map_or(0, |t| t.elapsed().as_millis().min(250) as i64)
    }
    pub fn sample(&mut self) {
        self.sampled = Some(Instant::now());
    }
}
impl Player {
    pub fn sync_room(
        &mut self,
        position_ms: i64,
        playing: bool,
        seek: bool,
        cx: &mut Context<Self>,
    ) {
        if !self.in_room || self.session.is_none() {
            return;
        }
        let transition = playing == self.paused();
        if !playing && transition {
            self.set_paused(true, cx);
        }
        if self.drag == Some(Drag::Time) {
            return;
        }
        let elapsed = if playing && !transition {
            self.room_clock.elapsed_ms()
        } else {
            0
        };
        let drift = position_ms.saturating_sub(self.position_ms().saturating_add(elapsed));
        let magnitude = drift.unsigned_abs();
        let correction = &mut self.room_clock.correction;
        let old_rate = correction.rate;
        let hard_seek = magnitude > if correction.tuned { 600 } else { 1200 };
        let reposition =
            seek || (self.state.ready && (hard_seek || (transition && magnitude > 200)));
        if reposition || !playing || transition || !self.state.ready {
            correction.reset();
        } else {
            correction.update(drift, Instant::now());
        }
        let rate = correction.rate;
        if (rate - old_rate).abs() > 0.001 {
            self.set_rate(rate, cx);
        }
        if reposition {
            self.seek(position_ms, cx);
        }
        if playing && transition {
            self.set_paused(false, cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rate_hysteresis_ignores_noise_and_stops_before_overshoot() {
        let mut rate = RateControl {
            tuned: false,
            ..Default::default()
        };
        let t = Instant::now();
        for (ms, drift, expected) in [
            (0, 300, 1.),
            (400, 190, 1.),
            (500, 250, 1.),
            (1240, 210, 1.),
            (1250, 220, 1.03),
            (1500, 100, 1.03),
            (1700, 79, 1.),
            (1900, -400, 1.),
            (2700, -320, 0.97),
            (2900, 100, 1.),
        ] {
            rate.update(drift, t + Duration::from_millis(ms));
            assert_eq!(rate.rate, expected);
        }
    }
}
