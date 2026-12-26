//! Match the numbering already used on disk. A catalog lookup never changes
//! the library's metadata or artwork.
use super::follow::{Engine, Listing};
use crate::{library::MediaItem, lookup::http::Network};
use anyhow::{Result, ensure};
use serde_json::Value;
use url::Url;

fn number(v: &Value) -> Option<i32> {
    v.as_i64()
        .and_then(|n| i32::try_from(n).ok())
        .or_else(|| v.as_str()?.parse().ok())
}
fn entries(v: &Value) -> impl Iterator<Item = &Value> {
    v.as_array().into_iter().flatten()
}
fn add(rows: &mut Vec<Listing>, season: i32, json: &Value, group: bool) {
    if season <= 0 {
        return;
    }
    for episode in entries(&json["episodes"]) {
        let n = if group {
            number(&episode["order"]).and_then(|n| n.checked_add(1))
        } else {
            number(&episode["episode_number"])
        };
        if let Some(n) = n
            && n > 0
        {
            rows.push(Listing {
                season,
                episode: n,
                air_date: episode["air_date"].as_str().map(str::to_owned),
            })
        }
    }
}

impl Engine {
    pub(super) fn listing(
        &self,
        member: &MediaItem,
        all: &[&MediaItem],
        key: &str,
    ) -> Result<Option<(String, Vec<Listing>)>> {
        let options: Value = self
            .lib
            .setting("metadata-options")?
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        let wanted: Value = self
            .lib
            .setting(&format!("wanted:{}", member.show_key()))?
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        let mut providers = Vec::new();
        if let Some(p) = all
            .iter()
            .filter(|x| !x.is_virtual)
            .filter_map(|x| x.metadata_provider.as_deref())
            .find(|p| matches!(*p, "tmdb" | "tvmaze"))
        {
            providers.push(p)
        }
        if options["providers"].is_array() {
            providers.extend(entries(&options["providers"]).filter_map(Value::as_str))
        } else {
            providers.extend(["tmdb", "tvmaze"])
        }
        let mut tried = std::collections::HashSet::new();
        for p in providers {
            if !matches!(p, "tmdb" | "tvmaze") || !tried.insert(p) {
                continue;
            }
            let id = std::iter::once(&member)
                .chain(all)
                .filter_map(|m| m.provider_id(p)?.parse::<i32>().ok())
                .find(|n| *n > 0)
                .or_else(|| {
                    if wanted["provider"] == p {
                        number(&wanted["providerId"])
                    } else {
                        number(&wanted["providerIds"][p])
                    }
                });
            let Some(id) = id.filter(|i| *i > 0) else {
                continue;
            };
            let network = Network::new(
                &self.lib,
                self.stop.clone(),
                if p == "tmdb" {
                    key.to_owned()
                } else {
                    String::new()
                },
                false,
                String::new(),
            )?;
            if p == "tmdb" && !network.has_tmdb() {
                continue;
            }
            let get = |path: &str| -> Result<Value> {
                let url = if p == "tmdb" {
                    let mut url = Url::parse(&format!("https://api.themoviedb.org/3/{path}"))?;
                    url.query_pairs_mut()
                        .append_pair("language", options["language"].as_str().unwrap_or("en-US"));
                    url
                } else {
                    Url::parse(&format!("https://api.tvmaze.com/{path}"))?
                };
                network.episode_list(url)
            };
            let mut rows = Vec::new();
            if p == "tvmaze" {
                let json = get(&format!("shows/{id}/episodes"))?;
                for e in entries(&json) {
                    if let (Some(season), Some(episode)) =
                        (number(&e["season"]), number(&e["number"]))
                        && season > 0
                        && episode > 0
                    {
                        rows.push(Listing {
                            season,
                            episode,
                            air_date: e["airdate"].as_str().map(str::to_owned),
                        });
                    }
                }
            } else {
                let dvd = member.numbering_order == "dvd";
                let group = if dvd {
                    let json = get(&format!("tv/{id}/episode_groups"))?;
                    let matches = entries(&json["results"])
                        .filter(|g| number(&g["type"]) == Some(3))
                        .filter_map(|g| g["id"].as_str())
                        .collect::<Vec<_>>();
                    (matches.len() == 1).then(|| matches[0].to_owned())
                } else {
                    member
                        .numbering_order
                        .strip_prefix("group:")
                        .map(str::to_owned)
                };
                if let Some(group) = group.filter(|g| {
                    !g.is_empty()
                        && g.bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
                }) {
                    let json = get(&format!("tv/episode_group/{group}"))?;
                    for g in entries(&json["groups"]) {
                        if let Some(n) = number(&g["order"]) {
                            add(&mut rows, n, g, true);
                        }
                    }
                }
                if rows.is_empty() && !dvd {
                    let json = get(&format!("tv/{id}"))?;
                    let seasons = entries(&json["seasons"])
                        .filter_map(|v| number(&v["season_number"]))
                        .filter(|n| *n > 0)
                        .collect::<Vec<_>>();
                    ensure!(seasons.len() <= 500, "Too many seasons.");
                    for n in seasons {
                        let json = get(&format!("tv/{id}/season/{n}"))?;
                        ensure!(
                            number(&json["season_number"]) == Some(n)
                                && json["episodes"].is_array(),
                            "Missing season details."
                        );
                        add(&mut rows, n, &json, false);
                    }
                }
            }
            if !rows.is_empty() {
                return Ok(Some((p.to_owned(), rows)));
            }
        }
        Ok(None)
    }
}
