//! Coalesce simultaneous HTTP ranges and read-ahead. The map keeps weak
//! references only, so abandoning the last consumer drops the WebRTC
//! request and sends cancel-read. The committed bytes outlive this reader.
use super::*;
use futures_util::{
    FutureExt,
    future::{BoxFuture, WeakShared},
    stream::FuturesUnordered,
};
use std::{collections::HashSet, time::Instant};

type Fetch = BoxFuture<'static, Result<Bytes, String>>;
const MAX_SEGMENT: u64 = 256 * 1024 * 1024;
const SLACK: u64 = 2 * 1024 * 1024;

#[derive(Default)]
pub(super) struct Reader {
    pending: Mutex<HashMap<u64, WeakShared<Fetch>>>,
    position: Mutex<Position>,
}

#[derive(Default, Clone, Copy)]
struct Position {
    anchor: Option<u64>,
    resume_at: Option<Instant>,
    epoch: u64,
    waits: usize,
}
struct Waiting<'a>(&'a Resources);
impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        let mut position = self.0.reader.position.lock().unwrap();
        position.waits -= 1;
        if position.waits == 0 {
            self.0.progress.wake.notify_one();
        }
    }
}

impl Resources {
    pub(super) fn request(&self, start: u64) {
        let mut position = self.reader.position.lock().unwrap();
        if let Some(old) = position.anchor {
            if self.stream.is_some() {
                if start != old + 1 && !self.store.has(start) {
                    position.epoch += 1;
                }
            } else {
                // Index probes inside the buffer don't move the playback head.
                if start.abs_diff(old) <= SLACK || self.store.has(start / CHUNK as u64) {
                    return;
                }
                position.epoch += 1;
            }
        }
        position.anchor = Some(start);
        position.resume_at = self
            .stream
            .is_none()
            .then(|| Instant::now() + Duration::from_secs(1));
        self.progress.wake.notify_one();
    }
    pub(super) fn played(&self, position: u64) {
        let mut state = self.reader.position.lock().unwrap();
        state.anchor = Some(position);
        state.resume_at = None;
        self.progress.wake.notify_one();
    }
    fn window(&self, position: u64) -> Window {
        let (_, ahead) = self.progress.window(self.media.length);
        let segments = self.stream.is_some();
        Window {
            from: if segments {
                position
            } else {
                position / CHUNK as u64
            },
            ahead,
            segments,
        }
    }
    pub(super) async fn size(&self, index: u64) -> Result<u64> {
        if let Some(length) = self.store.length(index) {
            return Ok(length as u64);
        }
        let stream = self.stream.as_ref().unwrap();
        let bytes = read_remote(
            self.pipe.clone(),
            &format!("stream/{}/{index}/size", stream.id),
            0,
            8,
        )
        .await?;
        let length = u64::from_le_bytes(
            bytes
                .try_into()
                .map_err(|_| anyhow!("Invalid stream size"))?,
        );
        ensure!((1..=MAX_SEGMENT).contains(&length), "Invalid stream size");
        Ok(length)
    }
    async fn download(&self, index: u64) -> Result<Bytes> {
        if let Some(bytes) = self.store.get(index).await {
            return Ok(bytes);
        }
        let data = if let Some(stream) = &self.stream {
            let length = self.size(index).await?;
            let id = format!("stream/{}/{index}", stream.id);
            let mut pieces = stream::iter((0..length).step_by(CHUNK).map(|at| {
                read_remote(
                    self.pipe.clone(),
                    &id,
                    at,
                    (length - at).min(CHUNK as u64) as usize,
                )
            }))
            .buffered(WINDOW / 2);
            let mut data = Vec::with_capacity(length as usize);
            while let Some(bytes) = pieces.next().await {
                data.extend(bytes?);
            }
            data
        } else {
            let offset = index * CHUNK as u64;
            read_remote(
                self.pipe.clone(),
                &self.media.id,
                offset,
                (self.media.length - offset).min(CHUNK as u64) as usize,
            )
            .await?
        };
        let bytes = Arc::new(data);
        let anchor = self
            .reader
            .position
            .lock()
            .unwrap()
            .anchor
            .unwrap_or_default();
        self.store
            .put(index, bytes.clone(), self.window(anchor))
            .await;
        self.progress.wake.notify_one();
        Ok(bytes)
    }
    pub(super) async fn unit(self: &Arc<Self>, index: u64, player: bool) -> Result<Bytes> {
        let _wait = if player && !self.store.has(index) {
            self.reader.position.lock().unwrap().waits += 1;
            Some(Waiting(self))
        } else {
            None
        };
        let task = {
            let mut pending = self.reader.pending.lock().unwrap();
            if let Some(task) = pending.get(&index).and_then(WeakShared::upgrade) {
                task
            } else {
                if pending.len() >= 512 {
                    pending.retain(|_, task| task.upgrade().is_some());
                }
                let reader = self.clone();
                let task = async move { reader.download(index).await.map_err(|e| e.to_string()) }
                    .boxed()
                    .shared();
                pending.insert(index, task.downgrade().unwrap());
                task
            }
        };
        task.await.map_err(anyhow::Error::msg)
    }
    pub(super) async fn prefetch(self: Arc<Self>) -> Result<()> {
        let count = self
            .stream
            .as_ref()
            .map_or_else(|| self.media.length.div_ceil(CHUNK as u64), |s| s.segments);
        let parallel = if self.stream.is_some() { 1 } else { WINDOW / 2 };
        let mut epoch = 0;
        let mut fetching = HashSet::new();
        let mut reads = FuturesUnordered::new();
        let mut retry = None;
        let mut disk_check = tokio::time::interval(Duration::from_secs(1));
        disk_check.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            let position = *self.reader.position.lock().unwrap();
            if epoch != position.epoch {
                reads.clear();
                fetching.clear();
                retry = None;
                epoch = position.epoch;
            }
            if let Some(anchor) = position.anchor {
                let window = self.window(anchor);
                let first = self.store.until(window.from);
                self.progress
                    .update(self.stream.as_ref(), self.media.length, anchor, first);
                let (ready, _) = self.progress.window(self.media.length);
                if ready
                    && position.waits == 0
                    && first < count
                    && position.resume_at.is_none_or(|at| Instant::now() >= at)
                    && retry.is_none_or(|at| Instant::now() >= at)
                {
                    let limit = self.store.limit(window, count);
                    let width = if retry.is_some() { 1 } else { parallel };
                    let mut next = first;
                    while reads.len() < width && next < limit {
                        if !self.store.has(next) && fetching.insert(next) {
                            let reader = self.clone();
                            let index = next;
                            reads.push(
                                async move { (index, reader.unit(index, false).await.is_ok()) },
                            );
                        }
                        next += 1;
                    }
                }
            }
            tokio::select! {
                _=self.progress.wake.notified()=>{},
                Some((index,ok))=reads.next(), if !reads.is_empty() => {
                    fetching.remove(&index);
                    if !ok {retry=Some(Instant::now()+Duration::from_secs(1));}
                    else if retry.is_some_and(|at| Instant::now()>=at) {retry=None;}
                },
                _=disk_check.tick()=>self.store.retry().await,
            }
        }
    }
}
