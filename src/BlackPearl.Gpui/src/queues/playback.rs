//! Queue indices are positions, not video identities. Shuffle is the exception:
//! two copies of the same video count as one pick per round.
use rand::seq::SliceRandom;
use std::collections::HashSet;

pub fn step(
    ids: &[String],
    position: Option<usize>,
    direction: i32,
    mut can_play: impl FnMut(&str) -> bool,
) -> Option<usize> {
    let mut index = match (position, direction) {
        (None, 1) => 0,
        (Some(i), 1 | -1) => i.checked_add_signed(direction as isize)?,
        _ => return None,
    };
    while let Some(id) = ids.get(index) {
        if can_play(id) {
            return Some(index);
        }
        index = index.checked_add_signed(direction as isize)?;
    }
    None
}

#[derive(Clone, Default)]
pub struct ShuffleOrder {
    scope: String,
    history: Vec<String>,
    position: usize,
    round_start: usize,
    upcoming: Option<String>,
    starts_round: bool,
    going_back: Option<String>,
}

impl ShuffleOrder {
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    pub fn played(&mut self, scope: &str, id: &str) {
        if self.scope != scope {
            self.reset();
            scope.clone_into(&mut self.scope);
        }
        if self.history.get(self.position).is_some_and(|v| v == id) {
            return;
        }
        let back = self.going_back.take().as_deref() == Some(id)
            && self.position > 0
            && self.history[self.position - 1] == id;
        if back {
            self.position -= 1;
        } else if self.history.get(self.position + 1).is_some_and(|v| v == id) {
            self.position += 1;
        } else {
            self.history.truncate(self.position + 1);
            self.history.push(id.into());
            self.position = self.history.len() - 1;
            if self.starts_round && self.upcoming.as_deref() == Some(id) {
                self.round_start = self.position;
            }
            self.round_start = self.round_start.min(self.position);
        }
        if self.upcoming.as_deref() == Some(id) {
            self.upcoming = None;
            self.starts_round = false;
        }
        const MAX_HISTORY: usize = 4000;
        if self.history.len() > MAX_HISTORY {
            self.history.remove(0);
            self.position -= 1;
            self.round_start = self.round_start.saturating_sub(1);
        }
    }

    pub fn next(
        &mut self,
        scope: &str,
        current: &str,
        pool: &[String],
        loop_all: bool,
        mut can_play: impl FnMut(&str) -> bool,
    ) -> Option<String> {
        self.played(scope, current);
        let members: HashSet<_> = pool.iter().map(String::as_str).collect();
        while let Some(ahead) = self.history.get(self.position + 1) {
            if members.contains(ahead.as_str()) && can_play(ahead) {
                return Some(ahead.clone());
            }
            self.history.remove(self.position + 1);
        }
        if let Some(kept) = self.upcoming.as_deref()
            && kept != current
            && members.contains(kept)
            && (loop_all || !self.starts_round)
            && can_play(kept)
        {
            return self.upcoming.clone();
        }

        let played: HashSet<_> = self
            .history
            .iter()
            .skip(self.round_start)
            .map(String::as_str)
            .collect();
        let mut choices: Vec<_> = members.into_iter().filter(|id| *id != current).collect();
        // Check files lazily, after shuffling. A drive may be asleep or offline.
        choices.shuffle(&mut rand::rng());
        let fresh = choices
            .iter()
            .copied()
            .find(|id| !played.contains(id) && can_play(id));
        self.starts_round = fresh.is_none() && loop_all;
        self.upcoming = if self.starts_round {
            choices
                .into_iter()
                .find(|id| played.contains(id) && can_play(id))
        } else {
            fresh
        }
        .map(String::from);
        self.upcoming.clone()
    }

    pub fn previous(
        &mut self,
        scope: &str,
        current: &str,
        pool: &[String],
        mut can_play: impl FnMut(&str) -> bool,
    ) -> Option<String> {
        self.played(scope, current);
        while self.position > 0 {
            let behind = &self.history[self.position - 1];
            if pool.contains(behind) && can_play(behind) {
                return Some(behind.clone());
            }
            self.position -= 1;
            self.history.remove(self.position);
            self.round_start = self.round_start.min(self.position);
        }
        None
    }

    // Merely checking whether Previous is enabled must never redirect a forward step.
    pub fn going_back(&mut self, id: &str) {
        self.going_back = Some(id.into());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pool() -> [String; 6] {
        ["e1", "e2", "e3", "e4", "e5", "e6"].map(String::from)
    }

    #[test]
    fn steps_skip_unavailable_files_and_keep_duplicates() {
        let ids = ["a", "missing", "a", "b"].map(String::from);
        let available = |id: &str| id != "missing";
        assert_eq!(step(&ids, None, 1, available), Some(0));
        assert_eq!(step(&ids, Some(0), 1, available), Some(2));
        assert_eq!(step(&ids, Some(2), -1, available), Some(0));
        assert_eq!(step(&ids, Some(3), 1, available), None);
        assert_eq!(step(&ids, Some(0), -1, available), None);
        assert_eq!(step(&ids, None, -1, available), None);
    }

    #[test]
    fn rounds_never_repeat_and_probing_previous_is_harmless() {
        let pool = pool();
        for _ in 0..200 {
            let mut order = ShuffleOrder::default();
            let mut path = vec![pool[0].clone()];
            for _ in 1..pool.len() * 4 {
                let now = path.last().unwrap();
                order.previous("show", now, &pool, |_| true);
                let next = order.next("show", now, &pool, true, |_| true).unwrap();
                assert_ne!(now, &next);
                order.previous("show", &next, &pool, |_| true);
                path.push(next);
            }
            for chunk in path.chunks(pool.len()) {
                assert_eq!(chunk.iter().collect::<HashSet<_>>().len(), pool.len());
            }
        }
    }

    #[test]
    fn keeps_upcoming_until_unavailable_and_retraces_steps() {
        let pool = pool();
        let mut order = ShuffleOrder::default();
        let first = order.next("q", "e1", &pool, false, |_| true).unwrap();
        assert_eq!(
            order.next("q", "e1", &pool, false, |_| true).as_ref(),
            Some(&first)
        );
        let second = order
            .next("q", "e1", &pool, false, |id| id != first)
            .unwrap();
        assert_ne!(first, second);
        order.played("q", &second);
        let third = order.next("q", &second, &pool, false, |_| true).unwrap();
        assert_eq!(
            order.previous("q", &third, &pool, |_| true).as_ref(),
            Some(&second)
        );
        order.going_back(&second);
        assert_eq!(
            order.next("q", &second, &pool, false, |_| true).as_ref(),
            Some(&third)
        );
        assert_eq!(
            order
                .previous("q", &third, &pool, |id| id != second)
                .as_deref(),
            Some("e1")
        );
        order.going_back("e1");
        assert!(order.previous("q", "e1", &pool, |_| true).is_none());
        assert_eq!(order.next("q", "e1", &pool, false, |_| true), Some(third));
    }

    #[test]
    fn manual_picks_count_once_and_switching_lists_resets_history() {
        let mut pool = pool().to_vec();
        pool.push("e2".into());
        let mut order = ShuffleOrder::default();
        order.next("q", "e1", &pool, false, |_| true);
        order.played("q", "e3");
        let mut seen = HashSet::from(["e1".to_string(), "e3".to_string()]);
        let mut current = String::from("e3");
        while let Some(next) = order.next("q", &current, &pool, false, |_| true) {
            assert!(seen.insert(next.clone()));
            current = next;
        }
        assert_eq!(seen.len(), 6);
        assert!(
            order
                .next("another", &current, &pool, false, |_| true)
                .is_some()
        );
        assert!(
            order
                .next("another", &current, &[current.clone()], true, |_| true)
                .is_none()
        );
        order.reset();
        assert!(
            order
                .previous("another", &current, &pool, |_| true)
                .is_none()
        );
    }
}
