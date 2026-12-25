//! Per-member library permissions. Only the public card can be serialized.
//! A watch request resolves its opaque id against the owner's current offer.
use super::{
    protocol::Wire,
    session::{Command, Session, Update},
};
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::time::Instant;

#[derive(Clone, Deserialize, Serialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct Browse {
    pub query: String,
    pub category: u8,
    pub parent_id: Option<String>,
    pub season: Option<i32>,
    pub page: usize,
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Card {
    pub id: String,
    pub title: String,
    pub caption: String,
    pub kind: String,
    pub level: String,
    pub season: Option<i32>,
    pub episode: Option<i32>,
    pub year: Option<i32>,
    pub overview: String,
}
#[derive(Clone, Deserialize, Serialize)]
pub(super) struct Page {
    pub entries: Vec<Card>,
    pub total: usize,
    pub page: usize,
    pub location: String,
}
pub(super) struct Offer {
    pub card: Card,
    pub path: String,
}
#[derive(Default)]
pub(super) struct Catalog {
    pub offers: Option<Vec<Offer>>,
    pub lease: Option<(String, String, Instant)>,
    pub viewing: Option<String>,
}
impl Catalog {
    pub fn share(&self) -> Wire {
        let msg = Wire::new("catalog-share").number(i64::from(self.offers.is_some()));
        if let Some((id, name, _)) = &self.lease {
            msg.with(
                &json!({"peer":id,"name":name,"location":"All titles","query":"","updatedAt":0}),
            )
        } else {
            msg
        }
    }
    fn page(&self, request: Browse) -> Result<Page> {
        ensure!(
            request.category <= 3
                && request.page <= 100000
                && request.query.encode_utf16().count() <= 100,
            "Invalid library search."
        );
        let query = request.query.to_lowercase();
        let kind = ["", "Movie", "Show", "Anime"][request.category as usize];
        let cards: Vec<_> = self
            .offers
            .iter()
            .flatten()
            .map(|offer| &offer.card)
            .filter(|card| {
                (kind.is_empty() || card.kind == kind)
                    && (query.is_empty() || card.title.to_lowercase().contains(&query))
            })
            .collect();
        let page = request.page.min(cards.len().saturating_sub(1) / 8);
        Ok(Page {
            entries: cards
                .iter()
                .skip(page * 8)
                .take(8)
                .map(|c| (*c).clone())
                .collect(),
            total: cards.len(),
            page,
            location: "All titles".into(),
        })
    }
}
impl Session {
    pub(super) async fn publish_catalog(&self) {
        let msg = self.catalog.share();
        for p in self.peers.values().filter(|p| p.negotiated) {
            let _ = p.send(&msg).await;
        }
        let _ = self.tx.try_send(Update::Browser(
            self.catalog.lease.as_ref().map(|(_, name, _)| name.clone()),
        ));
    }
    pub(super) async fn catalog_message(&mut self, id: &str, msg: Wire) -> Result<()> {
        match msg.kind.as_str() {
            "catalog-share" => {
                let _ = self
                    .tx
                    .try_send(Update::Sharing(id.into(), msg.number & 1 == 1));
                return Ok(());
            }
            "catalog-page" | "catalog-error" | "catalog-started" => {
                if self.catalog.viewing.as_deref() == Some(id) {
                    let _ = self.tx.try_send(Update::Catalog(id.into(), msg));
                }
                return Ok(());
            }
            "catalog-pointer"
            | "catalog-follow"
            | "catalog-view"
            | "catalog-artwork-chunk"
            | "catalog-drawn" => return Ok(()),
            _ => {}
        }
        let owns = self
            .catalog
            .lease
            .as_ref()
            .is_some_and(|(owner, _, _)| owner == id);
        let error = |s: &str| Wire::new("catalog-error").number(msg.number).with_text(s);
        let reply = if self.catalog.offers.is_none() {
            error("They have turned off library sharing.")
        } else if self.catalog.lease.is_some() && !owns {
            error("Someone else is browsing. Try again when they finish.")
        } else {
            match msg.kind.as_str() {
                "catalog-release" => {
                    self.catalog.lease = None;
                    self.publish_catalog().await;
                    return Ok(());
                }
                "catalog-browse" => {
                    let Ok(page) = msg.read().and_then(|b| self.catalog.page(b)) else {
                        return self.peers[id].send(&error("Invalid library search.")).await;
                    };
                    let Some(person) = self.roster.people.iter().find(|p| p.approved && p.id == id)
                    else {
                        return Ok(());
                    };
                    self.catalog.lease = Some((id.into(), person.name.clone(), Instant::now()));
                    if !owns {
                        self.publish_catalog().await;
                    }
                    Wire::new("catalog-page").number(msg.number).with(&page)
                }
                "catalog-renew" if owns => {
                    if let Some((_, _, time)) = &mut self.catalog.lease {
                        *time = Instant::now();
                    }
                    return Ok(());
                }
                "catalog-watch" if owns => {
                    let offer = self
                        .catalog
                        .offers
                        .iter()
                        .flatten()
                        .find(|o| Some(&o.card.id) == msg.target.as_ref());
                    if let Some(offer) = offer {
                        let cmd = Command::Start(offer.path.clone(), offer.card.title.clone(), 0);
                        if self.command(cmd).await.is_ok() {
                            Wire::new("catalog-started")
                                .to(msg.target.as_deref().unwrap_or_default())
                        } else {
                            error("That video could not be opened.")
                        }
                    } else {
                        error("This video is no longer available.")
                    }
                }
                "catalog-artwork" => error("Artwork is unavailable."),
                _ => error("Library browsing ended. Try again."),
            }
        };
        self.peers[id].send(&reply).await
    }
}
