use super::*;
use crate::library::camera::search::{Model, SearchJob};
use std::sync::{Arc, atomic::Ordering};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Status {
    Absent,
    Downloading(u8),
    Cancelling,
    DownloadFailed,
    Indexing(usize, usize),
    Ready(usize),
    IndexFailed,
    Removing,
    RemoveFailed,
}

pub(super) struct CameraSearch {
    model: Option<Model>,
    status: Status,
    job: Arc<SearchJob>,
    refresh_again: bool,
}

impl CameraSearch {
    pub(super) fn new(library: &Library) -> Self {
        let model = Model::installed(library);
        let status = if model.is_some() {
            Status::Ready(0)
        } else {
            Status::Absent
        };
        Self {
            model,
            status,
            job: Default::default(),
            refresh_again: false,
        }
    }
}

impl Settings {
    pub fn camera_model(&self) -> Option<Model> {
        match self.camera_search.status {
            Status::Indexing(..) | Status::Ready(_) => self.camera_search.model.clone(),
            _ => None,
        }
    }

    pub fn camera_search_hint(&self) -> &'static str {
        match self.camera_search.status {
            Status::Downloading(_) => "Downloading…",
            Status::Indexing(..) if self.camera_search.job.boost.load(Ordering::Relaxed) => {
                "Fast indexing…"
            }
            Status::Indexing(..) => "Indexing…",
            Status::Ready(_) => "",
            Status::Removing | Status::Cancelling => "Settings",
            Status::DownloadFailed | Status::IndexFailed | Status::RemoveFailed => "Check settings",
            Status::Absent => "Improve search",
        }
    }

    pub fn camera_speed_action(&self) -> Option<(&'static str, &'static str)> {
        let search = &self.camera_search;
        if !matches!(search.status, Status::Indexing(..)) || !search.job.can_boost() {
            return None;
        }
        let label = if search.job.boost.load(Ordering::Relaxed) {
            "Normal speed"
        } else {
            "Speed up"
        };
        Some((
            label,
            "Fast indexing uses more CPU and memory for this run.",
        ))
    }

    pub fn toggle_camera_speed(&mut self, cx: &mut Context<Self>) {
        if self.camera_speed_action().is_some() {
            self.camera_search
                .job
                .boost
                .fetch_xor(true, Ordering::Relaxed);
            cx.notify();
        }
    }

    pub fn refresh_camera_search(&mut self, changed: bool, cx: &mut Context<Self>) {
        match self.camera_search.status {
            Status::Indexing(..) => self.camera_search.refresh_again |= changed,
            Status::Ready(_) | Status::IndexFailed => {
                self.start_camera_job(Status::Indexing(0, 0), cx)
            }
            _ => {}
        }
    }

    fn start_camera_job(&mut self, job: Status, cx: &mut Context<Self>) {
        let controller = &mut self.camera_search;
        controller.job = Arc::default();
        let control = controller.job.clone();
        let model = controller.model.clone();
        controller.status = job;
        let library = self.library.clone();
        let (tx, mut rx) = tokio::sync::watch::channel(job);
        let work = cx.background_executor().spawn(async move {
            let report = |status| {
                tx.send_if_modified(|s| {
                    let changed = *s != status;
                    *s = status;
                    changed
                });
                !control.cancel.load(Ordering::Relaxed) && !tx.is_closed()
            };
            match job {
                Status::Downloading(_) => {
                    match Model::install(&library, |n| report(Status::Downloading(n))) {
                        Ok(model) => (Some(model), Status::Ready(0)),
                        Err(_) if control.cancel.load(Ordering::Relaxed) => (None, Status::Absent),
                        Err(_) => (None, Status::DownloadFailed),
                    }
                }
                Status::Removing => match model.as_ref().unwrap().remove() {
                    Ok(()) => (None, Status::Absent),
                    Err(_) => (model, Status::RemoveFailed),
                },
                _ => {
                    let mut last: Option<std::time::Instant> = None;
                    let result =
                        model
                            .as_ref()
                            .unwrap()
                            .refresh(&library, &control, |done, total| {
                                if last.is_none_or(|t| t.elapsed() >= Duration::from_millis(200)) {
                                    report(Status::Indexing(done, total));
                                    last = Some(std::time::Instant::now());
                                }
                            });
                    (
                        model,
                        result.map(Status::Ready).unwrap_or(Status::IndexFailed),
                    )
                }
            }
        });
        cx.spawn(async move |view, cx| {
            while rx.changed().await.is_ok() {
                let status = *rx.borrow_and_update();
                if view
                    .update(cx, |s, cx| {
                        if !s.camera_search.job.cancel.load(Ordering::Relaxed) {
                            s.camera_search.status = status;
                            cx.notify();
                        }
                    })
                    .is_err()
                {
                    return;
                }
            }
            let (model, status) = work.await;
            let _ = view.update(cx, |s, cx| {
                let c = &mut s.camera_search;
                c.model = model;
                c.status = status;
                let again = std::mem::take(&mut c.refresh_again);
                if matches!(job, Status::Indexing(..)) && c.job.cancel.load(Ordering::Relaxed) {
                    s.start_camera_job(Status::Removing, cx);
                } else if (matches!(job, Status::Downloading(_)) || again)
                    && matches!(status, Status::Ready(_))
                {
                    s.refresh_camera_search(false, cx);
                } else {
                    cx.emit(SettingsEvent::CameraSearchChanged);
                }
                cx.notify();
            });
        })
        .detach();
        cx.emit(SettingsEvent::CameraSearchChanged);
        cx.notify();
    }

    pub(super) fn camera_search_card(&self, cx: &Context<Self>) -> Div {
        let status = self.camera_search.status;
        let hint = match status {
            Status::Absent => "Find photos and videos by description in 50+ languages. The optional model downloads from Hugging Face. Files and searches stay on this device.".into(),
            Status::Downloading(n) => format!("Downloading the multilingual model · {n}% of 228 MB. Filename search is available."),
            Status::Cancelling => "Cancelling download…".into(),
            Status::DownloadFailed => "Download failed. Check your connection, free space and installation. Filename search is still available.".into(),
            Status::Indexing(_,0) => "Checking camera folders…".into(),
            Status::Indexing(n,total) if self.camera_search.job.boost.load(Ordering::Relaxed) =>
                format!("Fast indexing · {n} of {total}. Using more CPU and memory until indexing finishes."),
            Status::Indexing(n,total) => format!("Indexing photos and videos on this device · {n} of {total}. You can keep browsing."),
            Status::Ready(0) => "Search by filename or description. Removing the model also clears its local search index.".into(),
            Status::Ready(n) => format!("Search by filename or description. Skipped {n} unreadable files. Refresh My Camera to retry."),
            Status::IndexFailed => "Couldn’t build the local index. Check your folders and free space, then retry. Filename search is still available.".into(),
            Status::Removing => "Removing the model and local search index…".into(),
            Status::RemoveFailed => "Couldn’t remove the model and index. Close any other windows and try again.".into(),
        };
        let mut card = self
            .card()
            .flex_row()
            .items_center()
            .flex_wrap()
            .gap(px(12.))
            .child(
                col()
                    .flex_1()
                    .min_w(px(180.))
                    .gap(px(4.))
                    .child(title("My Camera search"))
                    .child(self.hint(hint)),
            );
        match status {
            Status::Absent | Status::DownloadFailed => card.child(self.primary_button(
                "camera-download",
                "Download · 228 MB",
                true,
                cx,
                |s, _, cx| {
                    s.start_camera_job(Status::Downloading(0), cx);
                    Ok(())
                },
            )),
            Status::Downloading(_) => {
                card.child(self.button("camera-cancel", "Cancel", true, cx, |s, _, _| {
                    s.camera_search.job.cancel.store(true, Ordering::Relaxed);
                    s.camera_search.status = Status::Cancelling;
                    Ok(())
                }))
            }
            Status::Cancelling | Status::Removing => card,
            _ => {
                if let Some((label, tip)) = self.camera_speed_action() {
                    card = card.child(
                        self.button("camera-speed", label, true, cx, |s, _, cx| {
                            s.toggle_camera_speed(cx);
                            Ok(())
                        })
                        .tooltip(crate::theme::hint(tip, self.theme)),
                    );
                }
                if status == Status::IndexFailed {
                    card =
                        card.child(self.button("camera-retry", "Retry", true, cx, |s, _, cx| {
                            s.start_camera_job(Status::Indexing(0, 0), cx);
                            Ok(())
                        }));
                }
                card.child(
                    self.button("camera-remove", "Remove model", true, cx, |s, _, cx| {
                        if matches!(s.camera_search.status, Status::Indexing(..)) {
                            s.camera_search.job.cancel.store(true, Ordering::Relaxed);
                            s.camera_search.status = Status::Removing;
                        } else {
                            s.start_camera_job(Status::Removing, cx);
                        }
                        Ok(())
                    }),
                )
            }
        }
    }
}
