use super::*;

// A provider order can already be chosen in the desktop database. Never
// silently interpret those episode numbers as the aired order.
pub(super) fn listing(p: &Providers, t: &mut Title, entries: &[MediaItem]) -> Result<()> {
    let order = entries
        .first()
        .map_or("aired", |i| i.numbering_order.as_str());
    ensure!(
        entries.iter().all(|i| i.numbering_order == order),
        "Conflicting episode orders."
    );
    p.ordered_episodes(t, order)
}

// A different order has to explain almost all the local titles and improve
// at least two. Treat incomplete or incomparable evidence as inconclusive.
pub(super) fn weigh(
    p: &Providers,
    t: &mut Title,
    entries: &[MediaItem],
    marked: bool,
) -> Result<Option<(String, String)>> {
    use crate::library::{
        holds_copies,
        order::{Evidence, can_choose},
    };
    if t.provider != "tmdb" || marked || holds_copies(entries) {
        return Ok(None);
    }
    let files = entries
        .iter()
        .filter(|i| i.available && !i.is_virtual && !i.metadata_locked);
    if !can_choose(files.clone()) {
        return Ok(None);
    }
    let evidence = Evidence::new(files);
    if !evidence.enough() {
        return Ok(None);
    }
    let agreement = |title: &Title| {
        evidence.agreement(|s, e| title.seasons.get(&s)?.episodes.get(&e)?.title.as_deref())
    };
    let (current, total) = agreement(t);
    let mut order = entries[0].numbering_order.clone();
    if total >= 3 && current * 10 < total * 9 {
        let mut alternatives = p.episode_groups(t.id)?;
        alternatives.push("aired".into());
        let mut best = None;
        let mut score = current;
        for other in alternatives.into_iter().filter(|o| o != &order) {
            p.net.stop.check()?;
            let mut candidate = t.clone();
            if other == "aired" {
                candidate = p.details(t)?;
            }
            p.ordered_episodes(&mut candidate, &other)?;
            let (agree, compared) = agreement(&candidate);
            if compared >= 3
                && agree * 10 >= compared * 9
                && agree >= current + 2.max(total.div_ceil(10))
                && agree > score
            {
                score = agree;
                best = Some((other, candidate));
            }
        }
        if let Some((chosen, title)) = best {
            order = chosen;
            *t = title;
        }
    }
    let signature = evidence.signature(&order);
    Ok(Some((order, signature)))
}

const DATE: &str = "The filename air date does not identify exactly one provider episode. Correct its numbering manually.";
const PART: &str = "Part-relative numbering needs an unambiguous provider season or broadcast break. Correct numbering manually if this part cannot be resolved.";
const RANGE: &str = "This absolute episode range spans provider seasons. Split the file or correct its numbering before matching.";

#[derive(Default)]
pub(super) struct Index {
    absolute: Vec<(i32, i32)>,
    by_date: HashMap<String, Vec<(i32, i32)>>,
    starts: Vec<usize>,
    expected_parts: usize,
}

#[derive(Default)]
pub(super) struct Mapping {
    pub numbers: Option<(i32, i32, i32)>,
    absolute: Option<(i32, Option<i32>)>,
    conflict: Option<&'static str>,
    date: bool,
}

impl Mapping {
    pub fn apply(&self, item: &mut MediaItem) {
        if let Some(reason) = self.conflict {
            item.numbering_conflict = Some(reason.into());
        }
        if self.date {
            item.numbering_order = "aired".into();
            item.season = None;
            item.episode = None;
            item.episode_end = None;
            item.absolute_episode = None;
            item.absolute_episode_end = None;
            item.source_part = None;
            item.source_part_episode = None;
            item.source_part_episode_end = None;
        }
        if let Some((n, end)) = self.absolute {
            item.absolute_episode = Some(n);
            item.absolute_episode_end = end;
        }
        if self.numbers.is_some() && (self.date || self.absolute.is_some()) {
            item.numbering_conflict = None;
        }
    }
}

impl Index {
    pub fn new(t: &Title, entries: &[MediaItem]) -> Self {
        let mut result = Self {
            expected_parts: entries
                .iter()
                .filter_map(|i| usize::try_from(i.source_part?).ok())
                .max()
                .unwrap_or(1),
            ..Default::default()
        };
        for (&s, season) in &t.seasons {
            let mut last = None;
            for (&e, ep) in &season.episodes {
                if let Some(date) = &ep.air_date {
                    result.by_date.entry(date.clone()).or_default().push((s, e));
                }
                if s == 0 {
                    continue;
                }
                let current = day(ep.air_date.as_deref());
                if result.absolute.last().is_none_or(|(prev, _)| *prev != s)
                    || current
                        .zip(last)
                        .is_some_and(|(a, b)| a.signed_duration_since(b).num_days() >= 42)
                {
                    result.starts.push(result.absolute.len());
                }
                result.absolute.push((s, e));
                last = current;
            }
        }
        result
    }
    pub fn resolve(&self, item: &MediaItem, mode: Mode) -> Mapping {
        let mut result = Mapping::default();
        if item.is_bonus
            || item
                .numbering_conflict
                .as_deref()
                .is_some_and(|v| !matches!(v, DATE | PART | RANGE))
        {
            return result;
        }
        if mode != Mode::Retry
            && !item.is_virtual
            && !locked(item, "Season")
            && !locked(item, "Episode")
        {
            if let Some(date) = item.air_date.as_ref().filter(|_| {
                item.numbering_source.as_deref() == Some("date") || item.episode.is_none()
            }) {
                result.date = true;
                match self.by_date.get(date).map(Vec::as_slice) {
                    Some(&[(s, e)]) => result.numbers = Some((s, e, e)),
                    _ => result.conflict = Some(DATE),
                }
                return result;
            }
            let mut absolute = item.absolute_episode.or_else(|| {
                (item.numbering_order == "absolute" && item.season != Some(0))
                    .then_some(item.episode)
                    .flatten()
            });
            let mut end = item.absolute_episode_end.or(item.episode_end);
            if let Some(part) = item.source_part.filter(|n| *n > 1) {
                let mapped = (|| {
                    let n = usize::try_from(part).ok()?;
                    let start = i32::try_from(*self.starts.get(n - 1)?).ok()?;
                    let limit =
                        i32::try_from(self.starts.get(n).copied().unwrap_or(self.absolute.len()))
                            .ok()?;
                    let local = item.source_part_episode?;
                    let last = item.source_part_episode_end.unwrap_or(local);
                    if self.expected_parts != self.starts.len()
                        || local < 1
                        || last < local
                        || start.checked_add(last)? > limit
                    {
                        return None;
                    }
                    Some((start + local, (last > local).then_some(start + last)))
                })();
                let Some((start, last)) = mapped else {
                    result.conflict = Some(PART);
                    return result;
                };
                absolute = Some(start);
                end = last;
            }
            if let Some(n) = absolute {
                let Some(&(s, e)) = n.checked_sub(1).and_then(|i| self.absolute.get(i as usize))
                else {
                    return result;
                };
                let last = end.filter(|last| *last > n);
                let Some(&(last_s, last_e)) = self
                    .absolute
                    .get((last.unwrap_or(n) - 1) as usize)
                    .filter(|(season, _)| *season == s)
                else {
                    result.conflict = Some(RANGE);
                    return result;
                };
                result.absolute = Some((n, last));
                result.numbers = Some((last_s, e, last_e));
                return result;
            }
        }
        if item.numbering_conflict.is_none()
            && let Some(e) = item.episode
        {
            result.numbers = Some((item.season.unwrap_or(1), e, item.episode_end.unwrap_or(e)));
        }
        result
    }
}
