//! Explicitly opt-in, development-build-only view of synthetic guest media.
//! The preview speaks to no peer and reads no files from the user's library.
use super::*;
use crate::library::MediaItem;
use std::{env, path::PathBuf, sync::Arc};

pub(super) fn library() -> Option<Arc<catalog::Offers>> {
    if env::var("BLACKPEARL_DEV_LAUNCH").as_deref() != Ok("1")
        || env::var("BLACKPEARL_GPUI_GUEST_FIXTURE").as_deref() != Ok("1")
        || env::args_os().any(|arg| arg == "--data-dir")
    {
        return None;
    }
    let path = PathBuf::from(env::var_os("BLACKPEARL_GPUI_DATA")?)
        .canonicalize()
        .ok()?;
    if !path.is_dir()
        || crate::default_profile()
            .and_then(|p| p.canonicalize().ok())
            .as_ref()
            == Some(&path)
    {
        return None;
    }
    let mut items = vec![];
    for (i, title) in [
        "Amber Island",
        "Borrowed Light",
        "City of Snow",
        "Drifting North",
        "Evening at the Observatory",
        "Finding Home",
        "Glassworks",
        "Harvest Moon",
        "Into the Blue",
        "Juniper",
        "Knots",
        "Loose Threads",
        "Moonlight Crossing",
        "North of Here",
        "Old Harbour",
        "Paper Planes",
        "Quiet Waters",
        "Red River",
        "Solstice",
    ]
    .into_iter()
    .enumerate()
    {
        items.push(MediaItem{id:format!("movie-{i}"),title:title.into(),year:Some(2025-i as i32),
            runtime_minutes:Some(90+i as i32),
            position_ms:if i==0{324000}else{0},last_played:100,
            overview:Some("A cartographer follows an unfinished route along the coast. At the final stop, a lighthouse keeper offers a different account of the island’s past.".into()),
            ..Default::default()});
    }
    for (series, kind) in [("Beacon Hill", "Show"), ("Golden Sky", "Anime")] {
        for season in 1..=2 {
            for episode in 1..=7 {
                let title = [
                    "A signal in the fog",
                    "Across the water",
                    "A very long day on the other side of the harbour",
                    "At the gate",
                    "Last train",
                    "The letter",
                    "New directions",
                ][episode - 1];
                items.push(MediaItem{id:format!("{kind}-{season}-{episode}"),kind:kind.into(),series:Some(series.into()),year:Some(2023),title:series.into(),
                    season:Some(season),episode:Some(episode as i32),episode_title:Some(title.into()),runtime_minutes:Some(42),
                    episode_overview:Some("The crew returns to the harbour to investigate a signal from the old lighthouse.".into()),
                    ..Default::default()});
            }
        }
    }
    Some(catalog::Offers::new(items))
}
pub(super) fn posters(page: &mut Page) {
    for c in &mut page.entries {
        if c.title == "Finding Home" {
            continue;
        }
        let n = c.id.bytes().map(usize::from).sum::<usize>();
        let (sky, sea, light) = [
            ("28496b", "102134", "f6c6a2"),
            ("8b553b", "311627", "ffe88b"),
            ("2d635c", "13283b", "dbefac"),
            ("756199", "241f3f", "fce4dd"),
            ("365568", "132a3a", "f6b6a3"),
        ][n % 5];
        let width = if c.level == "episode" { 882 } else { 336 };
        let x = width * (n % 5 + 2) / 8;
        let svg = format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="{width}" height="496" viewBox="0 0 {width} 496">
            <defs><linearGradient id="sky" x2="0" y2="1"><stop stop-color="#{sky}"/><stop offset="1" stop-color="#{light}"/></linearGradient></defs>
            <rect width="100%" height="100%" fill="url(#sky)"/>
            <circle cx="{x}" cy="175" r="78" fill="#{light}"/>
            <path d="M0 271 L112 180 245 295 350 219 512 272 650 166 810 245 900 212 V500 H0Z" fill="#{sky}"/>
            <path d="M0 208 L102 274 210 227 440 302 600 263 740 305 900 226 V500 H0Z" fill="#{sea}"/>
            <path d="M0 314 H900 L0 430Z" fill="#{sky}"/>
            <path d="M0 320 H290 L0 332Z M55 348 H341 L140 352Z" fill="#{light}" opacity=".67"/>
            </svg>"##
        );
        c.image = Some(Arc::new(Image::from_bytes(
            ImageFormat::Svg,
            svg.into_bytes(),
        )));
    }
}
impl Rooms {
    pub(in crate::rooms) fn open_guest_fixture(&mut self, cx: &mut Context<Self>) {
        if self.guest.fixture.is_some() && !self.guest.opened && self.sender.is_none() {
            self.guest.opened = true;
            self.roster.people = vec![protocol::Person {
                id: "synthetic-guest-owner".into(),
                name: "Alex".into(),
                approved: true,
                is_host: true,
                ..Default::default()
            }];
            self.host_queues = Some(serde_json::json!({
                "queues":[{"id":"q","name":"Movie night","mediaIds":[]}],
                "media":[], "activeIndex":-1
            }));
            self.browse_catalog("synthetic-guest-owner".into(), Browse::default(), cx);
        }
    }
}
