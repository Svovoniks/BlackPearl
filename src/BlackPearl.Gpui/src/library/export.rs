//! Kodi-compatible sidecars. Use the local values from before TMDB enrichment,
//! and retain extensions from other media managers when updating an NFO.
use super::*;
use quick_xml::{Reader, escape::escape, events::Event};
use std::{
    collections::HashSet,
    fs,
    io::{Read, Write},
};

#[derive(Default)]
struct Fields {
    names: HashSet<&'static str>,
    xml: String,
}

impl Fields {
    fn tag(&mut self, name: &'static str, value: impl ToString) {
        self.names.insert(name);
        self.xml.push_str(&format!(
            "  <{name}>{}</{name}>\n",
            escape(value.to_string())
        ));
    }

    fn optional(&mut self, name: &'static str, value: Option<impl ToString>) {
        if let Some(value) = value {
            self.tag(name, value);
        }
    }

    fn common(&mut self, item: &MediaItem, episode: bool) {
        self.tag("lockdata", item.metadata_locked);
        self.tag("lockedfields", item.locked_fields.join("|"));
        for genre in &item.genres {
            self.tag("genre", genre);
        }
        if !episode {
            let ids = item.provider_ids.iter().collect::<BTreeMap<_, _>>();
            for (provider, id) in ids {
                self.names.insert("uniqueid");
                self.xml.push_str(&format!(
                    "  <uniqueid type=\"{}\">{}</uniqueid>\n",
                    escape(provider),
                    escape(id)
                ));
            }
        }
    }

    fn document(&self, root: &str, previous: &str) -> Result<String> {
        let mut start = format!("<{root}>");
        let mut other = String::new();
        if !previous.trim().is_empty() {
            let source = previous.trim_start_matches('\u{feff}');
            let mut reader = Reader::from_str(source);
            let mut depth = 0usize;
            let mut retain = None;
            let mut opened = false;
            loop {
                let pos = reader.buffer_position() as usize;
                let event = reader.read_event()?;
                let end = reader.buffer_position() as usize;
                match &event {
                    Event::Start(e) | Event::Empty(e) => {
                        let empty = matches!(&event, Event::Empty(_));
                        ensure!(depth < 64, "NFO too deeply nested");
                        let tag = e.name();
                        let name = std::str::from_utf8(tag.as_ref())?;
                        if depth == 0 {
                            ensure!(!opened && name == root, "A different NFO already exists.");
                            opened = true;
                            start = if empty {
                                format!("<{}>", std::str::from_utf8(e.as_ref())?)
                            } else {
                                source[pos..end].into()
                            };
                        } else if depth == 1 && !self.names.contains(name) {
                            retain = Some(pos);
                        }
                        if !empty {
                            depth += 1;
                        }
                    }
                    Event::End(_) => {
                        depth = depth.checked_sub(1).context("Unexpected closing tag")?
                    }
                    Event::DocType(_) => {
                        anyhow::bail!("Cannot replace an NFO with a document type.")
                    }
                    Event::Eof => break,
                    Event::Text(t) if !t.xml_content()?.trim().is_empty() && depth < 2 => {
                        anyhow::bail!("Cannot replace a text-only NFO.")
                    }
                    Event::Comment(_) if depth == 1 => retain = Some(pos),
                    _ => {}
                }
                if depth == 1
                    && let Some(begin) = retain.take()
                {
                    other.push_str("  ");
                    other.push_str(&source[begin..end]);
                    other.push('\n');
                }
            }
            ensure!(opened && depth == 0, "Invalid existing NFO.");
        }
        let xml = format!(
            "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n{start}\n{}{other}</{root}>\n",
            self.xml
        );
        ensure!(xml.len() <= 2_000_000, "NFO too large");
        ensure!(
            !xml.chars()
                .any(|c| c < ' ' && !matches!(c, '\t' | '\r' | '\n')),
            "Unsupported character in metadata."
        );
        Ok(xml)
    }

    fn save(&self, path: &Path, root: &str) -> Result<()> {
        let mut previous = String::new();
        let exists = match fs::symlink_metadata(path) {
            Ok(meta) => {
                ensure!(
                    meta.is_file() && meta.len() <= 2_000_000,
                    "Cannot update that NFO."
                );
                fs::File::open(path)?
                    .take(2_000_001)
                    .read_to_string(&mut previous)?;
                ensure!(previous.len() <= 2_000_000, "NFO too large");
                true
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
            Err(e) => return Err(e.into()),
        };
        let xml = self.document(root, &previous)?;
        if previous == xml {
            return Ok(());
        }
        // A rename from a path of unknown type looks like a moved directory
        // to the folder watcher. Both sides of this rename are sidecars.
        let mut pending = tempfile::Builder::new()
            .suffix(".tmp")
            .tempfile_in(path.parent().context("Missing video directory")?)?;
        pending.write_all(xml.as_bytes())?;
        pending.as_file().sync_all()?;
        if exists {
            pending.persist(path)?;
        } else {
            pending.persist_noclobber(path)?;
        }
        Ok(())
    }
}

impl MediaItem {
    pub(crate) fn export_nfo(&self) -> Result<()> {
        let video = Path::new(&self.path);
        ensure!(
            !self.is_virtual
                && !self.is_music()
                && video.is_absolute()
                && video.is_file()
                && names::video(video),
            "Only an available video can be exported."
        );
        let item = retention::local_copy(self)?;
        let episode = item.series.is_some();
        let mut file = Fields::default();
        if episode {
            file.tag(
                "title",
                item.episode_title
                    .clone()
                    .unwrap_or_else(|| item.episode_display_title()),
            );
            file.optional("plot", item.episode_overview.as_ref());
            file.optional("showtitle", item.series.as_ref());
            file.optional("season", item.season);
            file.optional("episode", item.episode);
            file.optional("episodeend", item.episode_end);
            file.optional("absoluteepisode", item.absolute_episode);
            file.optional("absoluteepisodeend", item.absolute_episode_end);
            file.optional("airsbefore_season", item.airs_before_season);
            file.optional("airsbefore_episode", item.airs_before_episode);
            file.optional("airsafter_season", item.airs_after_season);
            file.optional(
                "thumb",
                item.episode_poster
                    .as_ref()
                    .or(item.local_episode_poster_url.as_ref()),
            );
        } else {
            file.tag("title", &item.title);
            file.optional("plot", item.overview.as_ref());
            file.optional(
                "thumb",
                item.poster.as_ref().or(item.local_poster_url.as_ref()),
            );
        }
        file.optional("aired", item.air_date.as_ref());
        file.optional("year", item.year);
        file.optional("runtime", item.runtime_minutes);
        file.optional("originaltitle", item.original_title.as_ref());
        file.optional("rating", item.rating);
        file.common(&item, episode);
        for actor in &item.cast {
            file.names.insert("actor");
            file.xml.push_str(&format!(
                "  <actor><name>{}</name></actor>\n",
                escape(actor)
            ));
        }
        file.save(
            &video.with_extension("nfo"),
            if episode { "episodedetails" } else { "movie" },
        )?;
        if let (Some(series), Some(folder), Some(directory)) =
            (&item.series, &item.series_path, video.parent())
        {
            let folder = Path::new(folder);
            // A moved file can still have an old series path in the library.
            if !directory.ancestors().any(|p| p == folder) {
                return Ok(());
            }
            let mut show = Fields::default();
            show.tag("title", series);
            show.tag("displayorder", &item.numbering_order);
            show.optional("plot", item.overview.as_ref());
            show.optional("year", item.year);
            show.optional(
                "thumb",
                item.series_poster
                    .as_ref()
                    .or(item.local_poster_url.as_ref()),
            );
            show.common(&item, false);
            show.save(&folder.join("tvshow.nfo"), "tvshow")?;
            if directory != folder
                && let Some(number) = item.season
            {
                let mut season = Fields::default();
                season.tag("seasonnumber", number);
                season.optional("title", item.season_title.as_ref());
                season.optional("plot", item.season_overview.as_ref());
                season.optional(
                    "thumb",
                    item.season_poster
                        .as_ref()
                        .or(item.local_season_poster_url.as_ref()),
                );
                season.save(&directory.join("season.nfo"), "season")?;
            }
        }
        Ok(())
    }
}
