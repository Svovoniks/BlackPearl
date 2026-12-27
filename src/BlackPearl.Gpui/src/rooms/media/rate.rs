//! TransferMeter-compatible link capacity. Low demand (a pause, an index
//! probe, or an already-full playback buffer) is not a slow connection.
use std::{
    collections::VecDeque,
    sync::Mutex,
    time::{Duration, Instant},
};

const BUSY: usize = 8;
const WINDOW: Duration = Duration::from_secs(20);
const ENOUGH: Duration = Duration::from_secs(4);

#[derive(Default)]
pub(super) struct Meter(Mutex<Samples>);

#[derive(Default)]
struct Samples {
    active: usize,
    last_change: Option<Instant>,
    current: Option<Slice>,
    history: VecDeque<Slice>,
    last: Option<(Instant, u64)>,
}

struct Slice {
    start: Instant,
    busy: Duration,
    bytes: u64,
}

impl Samples {
    fn account(&mut self, now: Instant, bytes: usize) {
        let elapsed = self
            .last_change
            .replace(now)
            .map_or(Duration::ZERO, |old| now.saturating_duration_since(old));
        let current = self.current.get_or_insert(Slice {
            start: now,
            busy: Duration::ZERO,
            bytes: 0,
        });
        if self.active >= BUSY {
            current.busy += elapsed;
            current.bytes += bytes as u64;
        }
        if now.duration_since(current.start) >= Duration::from_secs(1) {
            let done = std::mem::replace(
                current,
                Slice {
                    start: now,
                    busy: Duration::ZERO,
                    bytes: 0,
                },
            );
            if !done.busy.is_zero() {
                self.history.push_back(Slice { start: now, ..done });
            }
        }
        while self
            .history
            .front()
            .is_some_and(|s| now.duration_since(s.start) > WINDOW)
        {
            self.history.pop_front();
        }
        if self.active < BUSY {
            return;
        }
        let mut busy = current.busy;
        let mut received = current.bytes;
        for old in &self.history {
            busy += old.busy;
            received += old.bytes;
        }
        if busy >= ENOUGH {
            self.last = Some((now, received.saturating_mul(8) / busy.as_millis() as u64));
        }
    }
}

pub(super) struct Transfer<'a> {
    meter: &'a Meter,
    pub bytes: usize,
}
impl Drop for Transfer<'_> {
    fn drop(&mut self) {
        let mut samples = self.meter.0.lock().unwrap();
        samples.account(Instant::now(), self.bytes);
        samples.active -= 1;
    }
}
impl Meter {
    pub fn started(&self) -> Transfer<'_> {
        let mut samples = self.0.lock().unwrap();
        samples.account(Instant::now(), 0);
        samples.active += 1;
        Transfer {
            meter: self,
            bytes: 0,
        }
    }
    pub fn rate(&self, max_age: Duration) -> Option<i64> {
        let mut samples = self.0.lock().unwrap();
        let now = Instant::now();
        samples.account(now, 0);
        let (at, kbps) = samples.last?;
        (at.elapsed() < max_age && (1..=10_000_000).contains(&kbps)).then_some(kbps as i64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn measure_only_sustained_demand_and_do_not_count_idle_time() {
        let mut m = Samples::default();
        let now = Instant::now();
        for second in 0..8 {
            m.active = 7;
            m.account(now + Duration::from_secs(second), 1_000_000);
        }
        assert!(m.last.is_none());
        m.active = BUSY;
        for second in 8..=11 {
            m.account(now + Duration::from_secs(second), 1_000_000);
        }
        assert_eq!(m.last.unwrap().1, 8000);
        m.active = 0;
        m.account(now + Duration::from_secs(35), 0);
        assert!(m.history.is_empty());
        m.active = BUSY;
        for second in 36..=39 {
            m.account(now + Duration::from_secs(second), 250_000);
        }
        assert_eq!(m.last.unwrap().1, 2000);
    }
    #[test]
    fn old_sample_can_inform_the_guest_without_renewing_the_report_to_the_host() {
        let meter = Meter::default();
        meter.0.lock().unwrap().last = Some((Instant::now() - Duration::from_secs(5), 2200));
        assert_eq!(meter.rate(Duration::from_secs(3)), None);
        assert_eq!(meter.rate(Duration::from_secs(60)), Some(2200));
    }
    #[test]
    fn canceled_requests_leave_the_meter() {
        let meter = Meter::default();
        let pending: Vec<_> = (0..BUSY).map(|_| meter.started()).collect();
        assert_eq!(meter.0.lock().unwrap().active, BUSY);
        drop(pending);
        assert_eq!(meter.0.lock().unwrap().active, 0);
        assert_eq!(meter.rate(Duration::from_secs(3)), None);
    }
}
