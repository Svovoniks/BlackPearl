use super::*;
use gpui::{ScrollStrategy, UniformListScrollHandle};

#[derive(Default)]
pub(crate) struct QueueData {
    pub rows: Vec<QueueRow>,
    pub current: Option<usize>,
    pub choices: Vec<(String, String)>,
    pub active: Option<String>,
    pub series: Option<String>,
    pub season: Option<i32>,
    pub music: bool,
    pub playing_in_queue: bool,
}

#[derive(Default)]
pub(crate) struct QueueRow {
    pub title: String,
    pub available: bool,
    pub done: bool,
    pub number: Option<i32>,
    pub minutes: Option<i32>,
}

#[derive(Debug, Clone)]
pub(crate) enum QueueRequest {
    Refresh,
    Mode(bool),
    Choose(String),
    CreateSeason,
    Edit(String, QueueChange),
    Add(usize),
}

#[derive(Default)]
pub(super) struct QueueMenu {
    pub data: QueueData,
    pub requested: bool,
    pub picking: bool,
    pub selected: Option<usize>,
    pub scroll: UniformListScrollHandle,
    pub error: Option<String>,
}

impl QueueMenu {
    pub fn episodes(&self) -> &'static str {
        if self.data.series.is_none() {
            "Off"
        } else if self.data.music {
            "Tracks"
        } else {
            "Episodes"
        }
    }

    pub fn active_name(&self) -> Option<&str> {
        let id = self.data.active.as_ref()?;
        self.data
            .choices
            .iter()
            .find(|(queue, _)| queue == id)
            .map(|(_, name)| name.as_str())
    }

    pub fn title(&self) -> &str {
        if self.queue_mode() || self.data.series.is_none() {
            self.active_name().unwrap_or("Queue")
        } else {
            self.episodes()
        }
    }

    pub fn detail(&self) -> String {
        if self.requested && self.data.active.is_none() {
            return String::new();
        }
        if !self.queue_mode() && self.data.series.is_none() {
            return "Off".into();
        }
        let count = self.data.rows.len();
        self.data.current.map_or_else(
            || format!("{count} videos"),
            |i| format!("{} / {count}", i + 1),
        )
    }

    pub fn queue_mode(&self) -> bool {
        self.requested || self.data.active.is_some()
    }

    pub fn visible_rows(&self) -> &[QueueRow] {
        if self.data.active.is_none() && (self.requested || self.data.series.is_none()) {
            &[]
        } else {
            &self.data.rows
        }
    }

    pub fn open(&mut self) {
        self.picking = false;
        self.error = None;
        self.selected = self.data.current;
        if let Some(i) = self.selected {
            self.scroll.scroll_to_item(i, ScrollStrategy::Nearest);
        }
    }

    pub fn update(&mut self, data: QueueData) {
        let switched = self.data.active != data.active;
        self.data = data;
        if switched {
            self.requested = self.data.active.is_some();
            self.scroll = UniformListScrollHandle::new();
            self.open();
        } else if self.selected.is_some_and(|i| i >= self.data.rows.len()) {
            self.selected = self.data.rows.len().checked_sub(1);
        }
    }

    pub fn activate(&mut self, action: Action, cx: &mut Context<Player>) -> bool {
        let request = match action {
            Action::QueueMode(on) => {
                self.picking = false;
                self.error = None;
                if self.queue_mode() == on {
                    return true;
                }
                self.requested = on;
                self.selected = if on { None } else { self.data.current };
                QueueRequest::Mode(on)
            }
            Action::PickQueue => {
                self.picking = !self.picking;
                return true;
            }
            Action::SwitchQueue(index) => {
                self.picking = false;
                let Some((id, _)) = self.data.choices.get(index) else {
                    return true;
                };
                QueueRequest::Choose(id.clone())
            }
            Action::CreateSeason => {
                self.picking = false;
                QueueRequest::CreateSeason
            }
            Action::SelectRow(index) => {
                self.selected = Some(index);
                self.scroll.scroll_to_item(index, ScrollStrategy::Nearest);
                return true;
            }
            Action::EditQueue(change) => {
                let Some(id) = self.data.active.clone() else {
                    return true;
                };
                self.selected = match change {
                    QueueChange::Earlier(row) => row.checked_sub(1),
                    QueueChange::Later(row) => Some(row + 1),
                    QueueChange::Remove(row) => Some(row),
                    QueueChange::AddPlaying => Some(self.data.rows.len()),
                };
                if let Some(i) = self.selected {
                    self.scroll.scroll_to_item(i, ScrollStrategy::Nearest);
                }
                QueueRequest::Edit(id, change)
            }
            _ => return false,
        };
        self.error = None;
        cx.emit(PlayerEvent::QueueRequest(request));
        true
    }
}
