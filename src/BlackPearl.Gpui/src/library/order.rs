//! Independent episode-title evidence for choosing between provider orders.
//! Use the original filename text, never a downloaded episode title.
use super::*;
use crate::lookup::matching::normalize;

pub(crate) fn can_choose<'a>(items: impl IntoIterator<Item = &'a MediaItem>) -> bool {
    let mut any = false;
    for i in items {
        any = true;
        if (i.numbering_order != "aired" && !i.numbering_order.starts_with("group:"))
            || i.locked("NumberingOrder")
            || i.absolute_episode.is_some()
            || i.source_part.is_some()
            || i.numbering_source.as_deref() == Some("date")
        {
            return false;
        }
    }
    any
}

pub(crate) struct Evidence(Vec<(i32, i32, String)>);
impl Evidence {
    pub(crate) fn new<'a>(items: impl IntoIterator<Item = &'a MediaItem>) -> Self {
        Self(
            items
                .into_iter()
                .filter_map(|i| {
                    if i.is_bonus
                        || i.is_virtual
                        || i.absolute_episode.is_some()
                        || i.source_part.is_some()
                        || i.numbering_source.as_deref() == Some("date")
                    {
                        return None;
                    }
                    let season = i.season.filter(|&s| s > 0)?;
                    let episode = i.episode?;
                    let title = if let Some(field) = i.tmdb_fields.get("episodeTitle") {
                        serde_json::from_str::<String>(field["original"].as_str()?).ok()?
                    } else {
                        if i.episode_source
                            .as_ref()
                            .is_some_and(|s| !s.contains("themoviedb.org"))
                        {
                            return None;
                        }
                        i.episode_title.clone()?
                    };
                    if generic(&title) || words(&title).is_empty() {
                        return None;
                    }
                    Some((season, episode, title))
                })
                .collect(),
        )
    }

    pub(crate) fn enough(&self) -> bool {
        self.0.len() >= 3
    }

    pub(crate) fn signature(&self, order: &str) -> String {
        let mut parts = self
            .0
            .iter()
            .map(|(s, e, t)| format!("{s}:{e}:{}", normalize(t, true)))
            .collect::<Vec<_>>();
        parts.sort();
        format!("{order}|{}", hash(&parts.join("\n")))
    }

    pub(crate) fn agreement<'a>(
        &self,
        episode: impl Fn(i32, i32) -> Option<&'a str>,
    ) -> (usize, usize) {
        let mut agree = 0;
        let mut compared = 0;
        for (s, e, name) in &self.0 {
            if let Some(title) = episode(*s, *e).filter(|t| !generic(t))
                && let Some(script) = script(title)
                && Some(script) == self::script(name)
            {
                compared += 1;
                let a = words(name);
                let b = words(title);
                if a.concat() == b.concat()
                    || (a.len() > 1
                        && b.len() > 1
                        && a.iter()
                            .filter(|word| b.contains(word))
                            .collect::<std::collections::HashSet<_>>()
                            .len()
                            * 10
                            >= 6 * a.len().max(b.len()))
                {
                    agree += 1;
                }
            }
        }
        (agree, compared)
    }
}
fn generic(title: &str) -> bool {
    static GENERIC: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)^\s*(?:episode|ep\.?|серия|эпизод|chapter|part|第)\s*\d+\s*(?:話|集)?\s*$")
            .unwrap()
    });
    GENERIC.is_match(title)
}
fn script(s: &str) -> Option<usize> {
    let mut counts = [0; 3];
    for c in s.chars() {
        let index = match c {
            'A'..='Z' | 'a'..='z' | 'À'..='ɏ' => 0,
            'Ѐ'..='ӿ' => 1,
            '぀'..='ヿ' | '㐀'..='鿿' | '가'..='힯' => 2,
            _ => continue,
        };
        counts[index] += 1;
    }
    (0..3)
        .rev()
        .filter(|&i| counts[i] > 0)
        .max_by_key(|&i| counts[i])
}

fn words(title: &str) -> Vec<String> {
    title
        .nfkd()
        .filter(|&c| !unicode_normalization::char::is_combining_mark(c))
        .collect::<String>()
        .to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter_map(|word| {
            Some(
                match word {
                    "" | "the" | "a" | "an" | "and" | "of" | "to" | "in" | "on" | "part" | "pt"
                    | "le" | "la" | "les" | "der" | "die" | "das" => return None,
                    "i" | "one" => "1",
                    "ii" | "two" => "2",
                    "iii" | "three" => "3",
                    "iv" => "4",
                    "v" => "5",
                    _ => word,
                }
                .to_owned(),
            )
        })
        .collect()
}
