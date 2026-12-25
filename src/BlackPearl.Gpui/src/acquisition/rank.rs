//! Rank a batch together. Prefer the user's search terms, then the encode and
//! group shared by other episodes and by the files already in their library.
use super::request::{Choice, Request};
use regex::Regex;
use std::{
    cmp::Reverse,
    collections::{HashMap, HashSet},
    sync::LazyLock,
};
use unicode_normalization::{UnicodeNormalization, char::is_combining_mark};

fn normalized(s: &str) -> String {
    s.nfd()
        .filter(|c| !is_combining_mark(*c))
        .flat_map(char::to_lowercase)
        .collect()
}
fn words(s: &str) -> HashSet<String> {
    normalized(s)
        .split(|c: char| !c.is_alphanumeric())
        .filter(|x| !x.is_empty())
        .map(str::to_owned)
        .collect()
}

pub(crate) fn best_title<'a>(titles: &'a [Choice], r: &Request, query: &str) -> Option<&'a Choice> {
    let key = |x: &str| {
        normalized(x)
            .chars()
            .filter(|c| c.is_alphanumeric())
            .collect::<String>()
    };
    let keys: HashSet<_> = [
        r.title.as_str(),
        r.original_title.as_deref().unwrap_or(""),
        query,
    ]
    .into_iter()
    .map(key)
    .filter(|k| !k.is_empty())
    .collect();
    let dated: HashSet<_> = r
        .year
        .into_iter()
        .flat_map(|year| keys.iter().map(move |k| format!("{k}{year}")))
        .collect();
    let mut named = titles.iter().filter(|x| keys.contains(&key(&x.title)));
    titles
        .iter()
        .find(|x| dated.contains(&key(&x.title)))
        .or_else(|| {
            if titles.len() == 1 {
                titles.first()
            } else {
                let first = named.next()?;
                named.next().is_none().then_some(first)
            }
        })
}

pub(crate) fn episode_in_name(title: &str) -> Option<String> {
    static CODE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)(?:^|[^a-z0-9])(?:s(\d{1,2})e(\d{1,3})|(\d{1,2})x(\d{1,3}))(?:$|\D)")
            .unwrap()
    });
    let m = CODE.captures(title)?;
    let num = |i| m.get(i)?.as_str().parse::<u16>().ok();
    Some(format!(
        "S{:02}E{:02}",
        num(1).or_else(|| num(3))?,
        num(2).or_else(|| num(4))?
    ))
}

fn group(s: &str) -> Option<&str> {
    static NOISE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)(?:\.(?:mkv|mp4|avi|m4v|ts|wmv)|\s*[\[(][^\])]*[\])]\s*|[\s.]+(?:eztv|rarbg|ettv|eztvx\.to))$").unwrap()
    });
    static TRAILING: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\S-([a-zA-Z0-9][a-zA-Z0-9_.]+)$").unwrap());
    let mut name = s.trim().rsplit(['/', '\\']).next()?;
    if let Some((prefix, _)) = name.strip_prefix('[').and_then(|s| s.split_once(']')) {
        return Some(prefix.trim());
    }
    while let Some(noise) = NOISE.find(name) {
        name = name[..noise.start()].trim_end()
    }
    let group = TRAILING.captures(name)?.get(1)?.as_str();
    (!matches!(group.to_ascii_lowercase().as_str(), "dl" | "rip" | "ray")
        && !group.bytes().all(|x| x.is_ascii_digit()))
    .then_some(group)
}

struct Name {
    words: HashSet<String>,
    group: HashSet<String>,
}
impl Name {
    fn new(s: &str, mut terms: HashSet<String>) -> Self {
        static NUMBER: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r"^(?:\d+(?:v\d+)?|s\d+e\d+(?:v\d+)?|e\d+|\d+x\d+|v\d+)$").unwrap()
        });
        terms.retain(|w| {
            !NUMBER.is_match(w)
                && !(w.len() == 8
                    && w.bytes().all(|c| c.is_ascii_hexdigit())
                    && w.bytes().any(|c| c.is_ascii_digit()))
        });
        Self {
            words: terms,
            group: words(group(s).unwrap_or_default()),
        }
    }
    fn distance(&self, other: &Name) -> usize {
        self.words
            .symmetric_difference(&other.words)
            .map(|word| {
                if self.group.contains(word) || other.group.contains(word) {
                    3
                } else {
                    1
                }
            })
            .sum()
    }
}
pub(super) fn distance(a: &str, b: &str) -> usize {
    Name::new(a, words(a)).distance(&Name::new(b, words(b)))
}

struct Score {
    name: Name,
    relevance: (usize, usize),
    library: usize,
}

pub(super) fn rank(choices: &mut [Choice], query: &str, existing: &[String]) {
    static NUMBER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\d+").unwrap());
    let terms = words(query);
    let disk: Vec<_> = existing.iter().map(|s| Name::new(s, words(s))).collect();
    let mut by_episode = HashMap::new();
    let mut batches: Vec<Vec<usize>> = Vec::new();
    let mut scores: Vec<Score> = Vec::with_capacity(choices.len());
    for (i, c) in choices.iter().enumerate() {
        let tokens = words(&c.title);
        let relevance = (
            terms.intersection(&tokens).count(),
            terms
                .difference(&tokens)
                .filter(|t| tokens.iter().any(|w| w.starts_with(t.as_str())))
                .count(),
        );
        let name = Name::new(&c.title, tokens);
        let library = disk.iter().map(|f| name.distance(f)).min().unwrap_or(0);
        scores.push(Score {
            name,
            relevance,
            library,
        });
        if c.matches {
            let b = *by_episode.entry(&c.episode).or_insert_with(|| {
                batches.push(vec![]);
                batches.len() - 1
            });
            let batch = &mut batches[b];
            if let Some(&prev) = batch.first() {
                match relevance.cmp(&scores[prev].relevance) {
                    std::cmp::Ordering::Less => continue,
                    std::cmp::Ordering::Greater => batch.clear(),
                    _ => {}
                }
            }
            batch.push(i);
        }
    }
    let weight = batches.len().saturating_sub(1).max(1);
    let diff = |i: usize, j: usize| scores[i].name.distance(&scores[j].name);
    let best = |e: usize, picks: Option<&[usize]>| {
        *batches[e]
            .iter()
            .min_by_key(|&&i| {
                let rest = batches
                    .iter()
                    .enumerate()
                    .filter(|(j, _)| *j != e)
                    .map(|(j, group)| match picks {
                        None => group.iter().map(|&n| diff(i, n)).min().unwrap_or_default(),
                        Some(indices) => diff(i, indices[j]),
                    })
                    .sum::<usize>();
                (
                    weight * scores[i].library + rest,
                    scores[i].name.group.is_empty(),
                    i,
                )
            })
            .unwrap()
    };
    let mut picks: Vec<_> = (0..batches.len()).map(|e| best(e, None)).collect();
    for _ in 0..8 {
        let mut changed = false;
        for e in 0..picks.len() {
            let i = best(e, Some(&picks));
            changed |= picks[e] != i;
            picks[e] = i;
        }
        if !changed {
            break;
        }
    }
    let selected: HashSet<_> = picks.iter().copied().collect();
    let mut order: Vec<_> = (0..choices.len()).collect();
    order.sort_by_cached_key(|&i| {
        let c = &choices[i];
        let episode = c.episode.as_deref().unwrap_or("");
        let key = NUMBER
            .replace_all(episode, |m: &regex::Captures| format!("{:0>6}", &m[0]))
            .into_owned();
        let cost = weight * scores[i].library
            + picks
                .iter()
                .filter(|&&j| choices[j].episode != c.episode)
                .map(|&j| diff(i, j))
                .sum::<usize>();
        (
            !selected.contains(&i),
            !c.matches,
            episode.is_empty(),
            !c.assignable,
            key,
            Reverse(scores[i].relevance),
            cost,
            scores[i].name.group.is_empty(),
            i,
        )
    });
    let sorted: Vec<_> = order
        .into_iter()
        .map(|i| std::mem::take(&mut choices[i]))
        .collect();
    for (target, c) in choices.iter_mut().zip(sorted) {
        *target = c;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn groups_numbers_and_batches() {
        assert_eq!(group("Show.S01E02.x265-MeGusta.EZTV"), Some("MeGusta"));
        assert_eq!(group("Show H 264-NTb [eztvx.to].mkv"), Some("NTb"));
        assert_eq!(group("Show - OVA"), None);
        assert_eq!(group("Show WEB-DL"), None);
        assert_eq!(
            distance(
                "[Alpha] Test - 02 [1080p] [ABCDEF12]",
                "[Alpha] Test S03E04 1080p"
            ),
            0
        );
        assert_eq!(distance("Test S01E02-Alpha", "Test S01E04-Beta"), 6);
        assert_eq!(
            episode_in_name("Demo.2x105.mkv").as_deref(),
            Some("S02E105")
        );
        let mut choices: Vec<_> = ["Beta", "Alpha", "Beta", "Alpha"]
            .iter()
            .enumerate()
            .map(|(i, g)| {
                let code = if i < 2 { "S01E10" } else { "S01E2" };
                Choice {
                    title: format!("Demo {code} 1080p-{g}"),
                    id: i.to_string(),
                    episode: Some(code.into()),
                    matches: true,
                    ..Default::default()
                }
            })
            .collect();
        rank(&mut choices, "Demo", &["Demo S01E03 1080p-Alpha".into()]);
        assert_eq!(
            choices.iter().map(|x| x.id.as_str()).collect::<Vec<_>>(),
            ["3", "1", "2", "0"]
        );
        rank(
            &mut choices,
            "Démó bét",
            &["Demo S01E03 1080p-Alpha".into()],
        );
        assert_eq!(choices[0].id, "2");
    }
}
