use super::*;
use crate::library::store;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use hmac::{Hmac, Mac};
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use rusqlite::TransactionBehavior;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use url::{Host as Address, Url};

pub(super) fn server(setting: &str) -> Result<String> {
    let value = match setting.trim() {
        "" | "https://watchroom-rooms.svovoniks.chatgpt.site" | "https://31-76-63-229.sslip.io" => {
            "https://backrooms.svovolabs.com"
        }
        other => other,
    };
    let url = Url::parse(value)?;
    let local = match url.host() {
        Some(Address::Domain("localhost")) => true,
        Some(Address::Ipv4(ip)) => ip.is_loopback(),
        Some(Address::Ipv6(ip)) => ip.is_loopback(),
        _ => false,
    };
    ensure!(
        (url.scheme() == "https" || (url.scheme() == "http" && local))
            && url.host().is_some()
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none(),
        "Invalid room server"
    );
    Ok(url.as_str().trim_end_matches('/').to_owned())
}

pub(super) fn link(pc: &str, code: &str, server: &str, name: &str) -> String {
    const ESCAPE: &AsciiSet = &NON_ALPHANUMERIC
        .remove(b'-')
        .remove(b'.')
        .remove(b'_')
        .remove(b'~');
    format!(
        "blackpearl://pair?v=1&pc={pc}&code={code}&server={}&name={}",
        utf8_percent_encode(server, ESCAPE),
        utf8_percent_encode(name, ESCAPE)
    )
}

pub(super) fn pc_id(key: &str) -> String {
    format!("{:X}", Sha256::digest(key.as_bytes()))[..32].into()
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut result = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        write!(result, "{b:02x}").unwrap();
    }
    result
}

pub(super) fn random_hex<const N: usize>() -> String {
    use rand::RngCore;
    let mut buf = [0; N];
    rand::rng().fill_bytes(&mut buf);
    hex(&buf)
}

pub(super) fn valid_hex(text: &str, length: usize) -> bool {
    text.len() == length && text.bytes().all(|b| b.is_ascii_hexdigit())
}

fn bytes(text: &str) -> Option<Vec<u8>> {
    if !matches!(text.len(), 32 | 64) || !valid_hex(text, text.len()) {
        return None;
    }
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&text[i..i + 2], 16).ok())
        .collect()
}

fn lan_mac(key: &str, nonce: &[u8]) -> Hmac<Sha256> {
    let mut mac = Hmac::<Sha256>::new_from_slice(key.as_bytes()).unwrap();
    mac.update(b"bp-remote-lan\n");
    mac.update(nonce);
    mac
}

pub(super) fn lan_session(key: &str) -> String {
    let nonce = rand::random::<[u8; 8]>();
    let tag = lan_mac(key, &nonce).finalize().into_bytes();
    hex(&nonce) + &hex(&tag[..8])
}

#[derive(Serialize, Deserialize)]
pub(super) struct Signal {
    pub phone: String,
    pub session: String,
    pub kind: String,
    pub payload: String,
    #[serde(default)]
    pub auth: String,
}

impl Signal {
    pub fn appropriate(&self, key: &str, issued: Option<&str>) -> bool {
        if !valid_hex(&self.session, 32)
            || !(self.phone == "pair" || valid_hex(&self.phone, 32))
            || self.payload.len() > 60_000
            || !matches!(self.kind.as_str(), "sdp" | "ice")
        {
            return false;
        }
        if let Some(session) = issued {
            return session.eq_ignore_ascii_case(&self.session);
        }
        let raw = bytes(&self.session).unwrap();
        lan_mac(key, &raw[..8])
            .verify_truncated_left(&raw[8..])
            .is_err()
    }
    fn mac(&self, key: &str, direction: &str) -> Option<Hmac<Sha256>> {
        let mut mac = Hmac::<Sha256>::new_from_slice(&bytes(key)?).ok()?;
        mac.update(b"bp-remote-v1");
        for field in [
            direction,
            &self.phone,
            &self.session,
            &self.kind,
            &self.payload,
        ] {
            mac.update(b"\n");
            mac.update(field.as_bytes());
        }
        Some(mac)
    }
    #[cfg(test)]
    pub fn sign_lan_offer(&mut self, key: &str) {
        self.auth =
            URL_SAFE_NO_PAD.encode(self.mac(key, "phone-lan").unwrap().finalize().into_bytes());
    }
    pub fn verify(&self, key: &str, lan: bool) -> bool {
        let Ok(auth) = URL_SAFE_NO_PAD.decode(&self.auth) else {
            return false;
        };
        self.mac(key, if lan { "phone-lan" } else { "phone" })
            .is_some_and(|mac| mac.verify_slice(&auth).is_ok())
    }
    pub fn answer(&self, key: &str, lan: bool, kind: &str, body: Value) -> Option<Signal> {
        let mut response = Signal {
            phone: self.phone.clone(),
            session: self.session.clone(),
            kind: kind.into(),
            payload: body.to_string(),
            auth: String::new(),
        };
        response.auth = URL_SAFE_NO_PAD.encode(
            response
                .mac(key, if lan { "pc-lan" } else { "pc" })?
                .finalize()
                .into_bytes(),
        );
        Some(response)
    }
}

pub(super) fn host_key(library: &Library) -> Result<String> {
    let mut db = library.connect()?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    ensure!(
        store::setting(&tx, "phoneRemote")?.as_deref() == Some("on"),
        "Phone access is off"
    );
    if let Some(key) = store::setting(&tx, "phoneRemoteHostKey")?.filter(|s| valid_hex(s, 64)) {
        return Ok(key);
    }
    let key = random_hex::<32>();
    store::put(&tx, "phoneRemoteHostKey", &key)?;
    tx.commit()?;
    Ok(key)
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Paired {
    pub id: String,
    pub name: String,
    pub secret: String,
    pub paired_at: i64,
    pub last_seen: i64,
    #[serde(default, alias = "Television")]
    pub television: bool,
    #[serde(default, alias = "ControlTv")]
    pub control_tv: bool,
}

impl Host {
    #[cfg(test)]
    pub(super) fn secret(&self, phone: &str) -> Option<String> {
        self.device_secret(phone, false)
    }

    pub(super) fn device_secret(&self, phone: &str, television: bool) -> Option<String> {
        if phone == "pair" {
            return if television {
                self.tv.code()
            } else {
                self.code()
            };
        }
        let saved = self.db.setting("phoneRemotePhones").ok()??;
        serde_json::from_str::<Vec<Paired>>(&saved)
            .ok()?
            .into_iter()
            .find(|p| {
                p.id.eq_ignore_ascii_case(phone)
                    && p.television == television
                    && valid_hex(&p.secret, 64)
            })
            .map(|p| p.secret)
    }

    #[cfg(test)]
    pub(super) fn greet(&self, phone: &str, key: &str, name: &str) -> Result<Paired> {
        self.greet_device(phone, key, name, false, None)
    }

    // Read, update and write in the same transaction. A concurrent lastSeen
    // update must never put back a phone removed through Settings.
    pub(super) fn greet_device(
        &self,
        phone: &str,
        key: &str,
        name: &str,
        television: bool,
        endpoint: Option<television::Endpoint>,
    ) -> Result<Paired> {
        let mut db = self.db.connect()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        ensure!(
            !self.stopped.load(Ordering::Acquire)
                && store::setting(&tx, "phoneRemote")?.as_deref() == Some("on"),
            "Phone access is off"
        );
        let mut phones: Vec<Paired> = store::get_json(&tx, "phoneRemotePhones")?;
        let now = chrono::Utc::now().timestamp_millis();
        let mut slot = self.pairing.lock().unwrap();
        let mut registry = self.tv.registry.lock().unwrap();
        let paired = if phone == "pair" {
            ensure!(
                if television {
                    registry.accepts(key, &phones)
                } else {
                    slot.as_ref()
                        .is_some_and(|(active, until)| active == key && Instant::now() < *until)
                },
                "Expired code"
            );
            let name: String = name
                .trim()
                .chars()
                .filter(|c| !c.is_control())
                .take(60)
                .collect();
            phones.push(Paired {
                id: random_hex::<16>(),
                secret: random_hex::<32>(),
                name: if name.is_empty() {
                    if television { "TV" } else { "Phone" }.into()
                } else {
                    name
                },
                paired_at: now,
                last_seen: now,
                television,
                control_tv: false,
            });
            phones.len() - 1
        } else {
            let i = phones
                .iter()
                .position(|p| {
                    p.id.eq_ignore_ascii_case(phone)
                        && p.television == television
                        && p.secret == key
                })
                .ok_or_else(|| anyhow::anyhow!("Phone removed"))?;
            phones[i].last_seen = now;
            i
        };
        store::put(&tx, "phoneRemotePhones", &serde_json::to_string(&phones)?)?;
        tx.commit()?;
        if phone == "pair" {
            if television {
                registry.consume();
            } else {
                slot.take();
            }
        }
        let device = phones.remove(paired);
        if let Some(endpoint) = endpoint {
            registry.connect(&device, endpoint);
        }
        self.event(PhoneEvent::Changed);
        Ok(device)
    }
}

pub(super) fn error(code: &str, message: &str) -> Value {
    json!({"type":"error","code":code,"message":message})
}

pub(super) fn command(state: &Value, msg: &Value) -> Result<Option<PhoneEvent>, Value> {
    let Some(action) = msg["action"].as_str() else {
        return Ok(None);
    };
    let num = msg["value"].as_f64();
    let value = match action {
        "volume" => num.map(|n| n.round().clamp(0., 100.) as i64),
        "seek-by" => num.map(|n| n.clamp(-86400000., 86400000.) as i64),
        "seek-to" => {
            num.map(|n| (n as i64).clamp(0, state["durationMs"].as_i64().unwrap_or(0).max(0)))
        }
        "audio-track" | "subtitle-track" => num
            .filter(|n| n.fract() == 0. && n.abs() <= i32::MAX as f64)
            .map(|n| n as i64),
        "play" | "pause" | "toggle" | "previous" | "next" | "stop" | "loop" | "shuffle"
        | "fullscreen" | "mute" => None,
        _ => return Ok(None),
    };
    if !matches!(action, "volume" | "mute") {
        if state["media"] != true {
            return Err(error("nothing-playing", "Nothing is playing on the PC."));
        }
        if matches!(action, "audio-track" | "subtitle-track") {
            if state["canChangeTracks"] != true {
                return Err(error(
                    "not-allowed",
                    "The PC can't change tracks right now.",
                ));
            }
            let tracks = if action == "audio-track" {
                "audioTracks"
            } else {
                "subtitleTracks"
            };
            let off = action == "subtitle-track" && value == Some(-1);
            if !off
                && !state[tracks]
                    .as_array()
                    .is_some_and(|list| list.iter().any(|t| t["id"].as_i64() == value))
            {
                return Ok(None);
            }
        } else if action != "fullscreen" && state["canControl"] != true {
            return Err(error(
                "not-allowed",
                "Only the person playing the video controls playback in this room.",
            ));
        } else if action == "fullscreen" && state["shown"] == false {
            return Err(error(
                "not-shown",
                "Open the player on the PC to go fullscreen.",
            ));
        }
    }
    if value.is_none()
        && matches!(
            action,
            "seek-by" | "seek-to" | "audio-track" | "subtitle-track" | "volume"
        )
    {
        return Ok(None);
    }
    Ok(Some(PhoneEvent::Command {
        action: action.into(),
        value,
    }))
}
