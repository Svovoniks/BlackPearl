// Adapted from GPUI 0.3.0 examples/input.rs (Apache-2.0, see ../LICENSE-gpui).
// Copyright 2022 - 2025 Zed Industries, Inc.
// Adds BlackPearl styling, scrolling, masking and text edit events.
use crate::theme::Theme;
use gpui::EventEmitter;
use std::ops::Range;

use gpui::{
    App, Bounds, ClipboardItem, Context, CursorStyle, ElementId, ElementInputHandler, Entity,
    EntityInputHandler, FocusHandle, Focusable, GlobalElementId, LayoutId, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, PaintQuad, Pixels, Point, ShapedLine,
    SharedString, Style, TextRun, UTF16Selection, UnderlineStyle, Window, actions, div, fill,
    point, prelude::*, px, relative, size,
};

use unicode_segmentation::*;

// WPF's ContextMenu captures the outside press. A left click only dismisses
// it, while another right click can open a different card's context menu.
// Dropdowns such as adjacent search filters have separate dismissal rules.
pub(crate) fn dismiss_context_click(event: &MouseDownEvent, window: &mut Window, cx: &mut App) {
    if event.button == MouseButton::Left {
        window.prevent_default();
        cx.stop_propagation();
    }
}

actions!(
    text_input,
    [
        Backspace,
        Delete,
        Left,
        Right,
        SelectLeft,
        SelectRight,
        WordLeft,
        WordRight,
        SelectWordLeft,
        SelectWordRight,
        SelectHome,
        SelectEnd,
        DeleteWordLeft,
        DeleteWordRight,
        ClearLine,
        DeleteToStart,
        DeleteToEnd,
        Undo,
        Redo,
        SelectAll,
        Deselect,
        Home,
        End,
        ShowCharacterPalette,
        Paste,
        PasteSelection,
        Cut,
        Copy,
        Submit,
        Escape,
    ]
);

#[derive(Clone, Debug)]
pub enum InputEvent {
    Changed(String),
    Submit,
    Escape,
}

impl EventEmitter<InputEvent> for TextInput {}

mod shortcuts;
pub use shortcuts::bind_keys;

// All desktop fields are single-line. Keep byte offsets on Unicode word
// boundaries, including when the caret is in the middle of a word.
fn word_left(text: &str, caret: usize) -> usize {
    text[..caret]
        .unicode_word_indices()
        .next_back()
        .map_or(0, |(i, _)| i)
}

fn word_right(text: &str, caret: usize) -> usize {
    text.unicode_word_indices()
        .find(|(i, _)| *i > caret)
        .map_or(text.len(), |(i, _)| i)
}

fn word_end(text: &str, caret: usize) -> usize {
    text[caret..]
        .unicode_word_indices()
        .next()
        .map_or(text.len(), |(i, word)| caret + i + word.len())
}

struct Snapshot {
    content: SharedString,
    selection: Range<usize>,
    reversed: bool,
}

pub struct TextInput {
    undo: Vec<Snapshot>,
    redo: Vec<Snapshot>,
    theme: Theme,
    borderless: bool,
    masked: bool,
    scroll: Pixels,
    focus_handle: FocusHandle,
    content: SharedString,
    placeholder: SharedString,
    selected_range: Range<usize>,
    selection_reversed: bool,
    marked_range: Option<Range<usize>>,
    last_layout: Option<ShapedLine>,
    last_bounds: Option<Bounds<Pixels>>,
    is_selecting: bool,
}

impl TextInput {
    pub fn new(placeholder: impl Into<SharedString>, theme: Theme, cx: &mut Context<Self>) -> Self {
        Self {
            undo: Vec::new(),
            redo: Vec::new(),
            theme,
            borderless: false,
            masked: false,
            scroll: px(0.),
            placeholder: placeholder.into(),
            content: SharedString::default(),
            focus_handle: cx.focus_handle().tab_stop(true),
            selected_range: 0..0,
            selection_reversed: false,
            marked_range: None,
            last_layout: None,
            last_bounds: None,
            is_selecting: false,
        }
    }

    pub fn set_placeholder(&mut self, text: &'static str, cx: &mut Context<Self>) {
        self.placeholder = text.into();
        cx.notify();
    }
    pub fn set_theme(&mut self, theme: Theme, cx: &mut Context<Self>) {
        self.theme = theme;
        cx.notify();
    }
    pub fn set_borderless(&mut self, borderless: bool, cx: &mut Context<Self>) {
        self.borderless = borderless;
        cx.notify();
    }

    pub fn set_masked(&mut self, masked: bool, cx: &mut Context<Self>) {
        self.undo.clear();
        self.redo.clear();
        self.masked = masked;
        cx.notify();
    }
    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        self.focus_handle.focus(window, cx);
    }
    pub fn value(&self) -> &str {
        &self.content
    }
    pub fn set_value(&mut self, value: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.undo.clear();
        self.redo.clear();
        self.content = value.into();
        self.selected_range = self.content.len()..self.content.len();
        self.marked_range = None;
        self.last_layout = None;
        self.scroll = px(0.);
        self.selection_reversed = false;
        cx.notify();
    }

    fn snapshot(&self) -> Snapshot {
        Snapshot {
            content: self.content.clone(),
            selection: self.selected_range.clone(),
            reversed: self.selection_reversed,
        }
    }

    fn remember_edit(&mut self) {
        // An IME composition is one edit. Never retain password history.
        if self.marked_range.is_some() || self.masked {
            return;
        }
        self.redo.clear();
        if self.content.len() > 64 * 1024 {
            self.undo.clear();
            return;
        }
        if self.undo.len() == 64 {
            self.undo.remove(0);
        }
        self.undo.push(self.snapshot());
    }

    fn history(&mut self, undo: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(old) = (if undo {
            self.undo.pop()
        } else {
            self.redo.pop()
        }) else {
            return;
        };
        let current = self.snapshot();
        if undo {
            self.redo.push(current);
        } else {
            self.undo.push(current);
        }
        self.content = old.content;
        self.selected_range = old.selection;
        self.selection_reversed = old.reversed;
        self.marked_range = None;
        self.edited(window, cx);
    }

    fn edited(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        window.notify_text_input_changed(&self.focus_handle);
        cx.emit(InputEvent::Changed(self.content.to_string()));
        cx.notify();
    }

    fn erase(&mut self, range: Range<usize>, window: &mut Window, cx: &mut Context<Self>) {
        if !range.is_empty() {
            self.replace_text_in_range(Some(self.range_to_utf16(&range)), "", window, cx);
        }
    }

    fn erase_word(&mut self, left: bool, window: &mut Window, cx: &mut Context<Self>) {
        let i = self.cursor_offset();
        let range = if !self.selected_range.is_empty() {
            self.selected_range.clone()
        } else if left {
            word_left(&self.content, i)..i
        } else {
            i..word_end(&self.content, i)
        };
        self.erase(range, window, cx);
    }

    fn drawn_offset(&self, byte: usize) -> usize {
        if self.masked {
            self.content[..byte].chars().count() * '•'.len_utf8()
        } else {
            byte
        }
    }

    fn content_offset(&self, byte: usize) -> usize {
        if self.masked {
            self.content
                .char_indices()
                .nth(byte / '•'.len_utf8())
                .map_or(self.content.len(), |(i, _)| i)
        } else {
            byte.min(self.content.len())
        }
    }

    fn left(&mut self, _: &Left, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            self.move_to(self.previous_boundary(self.cursor_offset()), window, cx);
        } else {
            self.move_to(self.selected_range.start, window, cx)
        }
    }

    fn right(&mut self, _: &Right, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            self.move_to(self.next_boundary(self.selected_range.end), window, cx);
        } else {
            self.move_to(self.selected_range.end, window, cx)
        }
    }

    fn select_left(&mut self, _: &SelectLeft, window: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.previous_boundary(self.cursor_offset()), window, cx);
    }

    fn select_right(&mut self, _: &SelectRight, window: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.next_boundary(self.cursor_offset()), window, cx);
    }

    fn select_all(&mut self, _: &SelectAll, window: &mut Window, cx: &mut Context<Self>) {
        self.move_to(0, window, cx);
        self.select_to(self.content.len(), window, cx)
    }

    fn home(&mut self, _: &Home, window: &mut Window, cx: &mut Context<Self>) {
        self.move_to(0, window, cx);
    }

    fn end(&mut self, _: &End, window: &mut Window, cx: &mut Context<Self>) {
        self.move_to(self.content.len(), window, cx);
    }

    fn backspace(&mut self, _: &Backspace, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            let prev = self.previous_boundary(self.cursor_offset());
            if self.cursor_offset() == prev {
                window.play_system_bell();
                return;
            }
            return self.erase(prev..self.cursor_offset(), window, cx);
        }
        self.replace_text_in_range(None, "", window, cx)
    }

    fn delete(&mut self, _: &Delete, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            let next = self.next_boundary(self.cursor_offset());
            if self.cursor_offset() == next {
                window.play_system_bell();
                return;
            }
            return self.erase(self.cursor_offset()..next, window, cx);
        }
        self.replace_text_in_range(None, "", window, cx)
    }

    fn on_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.focus_handle.focus(window, cx);
        self.is_selecting = true;
        window.request_virtual_keyboard();

        if event.modifiers.shift {
            self.select_to(self.index_for_mouse_position(event.position), window, cx);
        } else {
            self.move_to(self.index_for_mouse_position(event.position), window, cx)
        }
    }

    fn on_mouse_up(&mut self, _: &MouseUpEvent, _window: &mut Window, _: &mut Context<Self>) {
        self.is_selecting = false;
    }

    fn on_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_selecting {
            self.select_to(self.index_for_mouse_position(event.position), window, cx);
        }
    }

    fn show_character_palette(
        &mut self,
        _: &ShowCharacterPalette,
        window: &mut Window,
        _: &mut Context<Self>,
    ) {
        window.show_character_palette();
    }

    fn paste(&mut self, _: &Paste, window: &mut Window, cx: &mut Context<Self>) {
        self.paste_item(cx.read_from_clipboard(), window, cx);
    }

    fn paste_item(
        &mut self,
        item: Option<ClipboardItem>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(text) = item.and_then(|item| item.text()) {
            self.replace_text_in_range(None, &text.replace("\n", " "), window, cx);
        }
    }

    fn copy(&mut self, _: &Copy, _: &mut Window, cx: &mut Context<Self>) {
        if !self.masked && !self.selected_range.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(
                self.content[self.selected_range.clone()].to_string(),
            ));
        }
    }
    fn cut(&mut self, _: &Cut, window: &mut Window, cx: &mut Context<Self>) {
        if !self.masked && !self.selected_range.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(
                self.content[self.selected_range.clone()].to_string(),
            ));
            self.replace_text_in_range(None, "", window, cx)
        }
    }

    fn move_to(&mut self, offset: usize, window: &Window, cx: &mut Context<Self>) {
        self.selected_range = offset..offset;
        self.selection_reversed = false;
        window.notify_text_selection_changed(&self.focus_handle);
        cx.notify()
    }

    fn cursor_offset(&self) -> usize {
        if self.selection_reversed {
            self.selected_range.start
        } else {
            self.selected_range.end
        }
    }

    fn index_for_mouse_position(&self, position: Point<Pixels>) -> usize {
        if self.content.is_empty() {
            return 0;
        }

        let (Some(bounds), Some(line)) = (self.last_bounds.as_ref(), self.last_layout.as_ref())
        else {
            return 0;
        };
        if position.y < bounds.top() {
            return 0;
        }
        if position.y > bounds.bottom() {
            return self.content.len();
        }
        self.content_offset(line.closest_index_for_x(position.x - bounds.left() + self.scroll))
    }

    fn select_to(&mut self, offset: usize, window: &Window, cx: &mut Context<Self>) {
        if self.selection_reversed {
            self.selected_range.start = offset
        } else {
            self.selected_range.end = offset
        };
        if self.selected_range.end < self.selected_range.start {
            self.selection_reversed = !self.selection_reversed;
            self.selected_range = self.selected_range.end..self.selected_range.start;
        }
        window.notify_text_selection_changed(&self.focus_handle);
        cx.notify()
    }

    fn offset_from_utf16(&self, offset: usize) -> usize {
        let mut utf8_offset = 0;
        let mut utf16_count = 0;

        for ch in self.content.chars() {
            if utf16_count >= offset {
                break;
            }
            utf16_count += ch.len_utf16();
            utf8_offset += ch.len_utf8();
        }

        utf8_offset
    }

    fn offset_to_utf16(&self, offset: usize) -> usize {
        let mut utf16_offset = 0;
        let mut utf8_count = 0;

        for ch in self.content.chars() {
            if utf8_count >= offset {
                break;
            }
            utf8_count += ch.len_utf8();
            utf16_offset += ch.len_utf16();
        }

        utf16_offset
    }

    fn range_to_utf16(&self, range: &Range<usize>) -> Range<usize> {
        self.offset_to_utf16(range.start)..self.offset_to_utf16(range.end)
    }

    fn range_from_utf16(&self, range_utf16: &Range<usize>) -> Range<usize> {
        self.offset_from_utf16(range_utf16.start)..self.offset_from_utf16(range_utf16.end)
    }

    fn previous_boundary(&self, offset: usize) -> usize {
        self.content
            .grapheme_indices(true)
            .rev()
            .find_map(|(idx, _)| (idx < offset).then_some(idx))
            .unwrap_or(0)
    }

    fn next_boundary(&self, offset: usize) -> usize {
        self.content
            .grapheme_indices(true)
            .find_map(|(idx, _)| (idx > offset).then_some(idx))
            .unwrap_or(self.content.len())
    }
}

impl EntityInputHandler for TextInput {
    fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        actual_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        let range = self.range_from_utf16(&range_utf16);
        actual_range.replace(self.range_to_utf16(&range));
        Some(self.content[range].to_string())
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: self.range_to_utf16(&self.selected_range),
            reversed: self.selection_reversed,
        })
    }

    fn set_selected_text_range(
        &mut self,
        range_utf16: Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.selected_range = self.range_from_utf16(&range_utf16);
        self.selection_reversed = false;
        window.notify_text_selection_changed(&self.focus_handle);
        cx.notify();
    }

    fn text_length_utf16(
        &mut self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        Some(self.content.encode_utf16().count())
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        self.marked_range
            .as_ref()
            .map(|range| self.range_to_utf16(range))
    }

    fn unmark_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.marked_range = None;
        window.notify_text_input_changed(&self.focus_handle);
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = range_utf16
            .as_ref()
            .map(|range_utf16| self.range_from_utf16(range_utf16))
            .or(self.marked_range.clone())
            .unwrap_or(self.selected_range.clone());

        self.remember_edit();
        let sanitized = new_text.replace(['\r', '\n'], " ");
        let new_text = sanitized.as_str();
        self.content =
            (self.content[0..range.start].to_owned() + new_text + &self.content[range.end..])
                .into();
        self.selected_range = range.start + new_text.len()..range.start + new_text.len();
        self.selection_reversed = false;
        self.marked_range.take();
        self.edited(window, cx);
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        new_selected_range_utf16: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = range_utf16
            .as_ref()
            .map(|range_utf16| self.range_from_utf16(range_utf16))
            .or(self.marked_range.clone())
            .unwrap_or(self.selected_range.clone());

        self.remember_edit();
        let sanitized = new_text.replace(['\r', '\n'], " ");
        let new_text = sanitized.as_str();
        self.content =
            (self.content[0..range.start].to_owned() + new_text + &self.content[range.end..])
                .into();
        if !new_text.is_empty() {
            self.marked_range = Some(range.start..range.start + new_text.len());
        } else {
            self.marked_range = None;
        }
        let insertion_start_utf16 = self.offset_to_utf16(range.start);
        let inserted_length_utf16 = new_text.encode_utf16().count();
        self.selected_range = new_selected_range_utf16
            .map(|selected| {
                self.range_from_utf16(
                    &(insertion_start_utf16 + selected.start.min(inserted_length_utf16)
                        ..insertion_start_utf16 + selected.end.min(inserted_length_utf16)),
                )
            })
            .unwrap_or_else(|| range.start + new_text.len()..range.start + new_text.len());
        self.selection_reversed = false;

        self.edited(window, cx);
    }

    fn bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let last_layout = self.last_layout.as_ref()?;
        if last_layout.text != self.content {
            return None;
        }
        let range = self.range_from_utf16(&range_utf16);
        Some(Bounds::from_corners(
            point(
                bounds.left() - self.scroll + last_layout.x_for_index(range.start),
                bounds.top(),
            ),
            point(
                bounds.left() - self.scroll + last_layout.x_for_index(range.end),
                bounds.bottom(),
            ),
        ))
    }

    fn selection_bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        bounds: Bounds<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<Bounds<Pixels>> {
        self.bounds_for_range(range_utf16, bounds, window, cx)
            .into_iter()
            .collect()
    }

    fn character_index_for_point(
        &mut self,
        point: gpui::Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        let line_point = self.last_bounds?.localize(&point)?;
        let last_layout = self.last_layout.as_ref()?;

        if last_layout.text != self.content {
            return None;
        }
        let utf8_index = last_layout.closest_index_for_x(line_point.x + self.scroll);
        Some(self.offset_to_utf16(utf8_index))
    }
}

struct TextElement {
    input: Entity<TextInput>,
}

struct PrepaintState {
    scroll: Pixels,
    line: Option<ShapedLine>,
    cursor: Option<PaintQuad>,
    selection: Option<PaintQuad>,
}

impl Element for TextElement {
    type RequestLayoutState = ();
    type PrepaintState = PrepaintState;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        style.size.height = window.line_height().into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let input = self.input.read(cx);
        let content = input.content.clone();
        let selected_range = input.drawn_offset(input.selected_range.start)
            ..input.drawn_offset(input.selected_range.end);
        let cursor = input.drawn_offset(input.cursor_offset());
        let style = window.text_style();

        let (display_text, text_color) = if content.is_empty() {
            (input.placeholder.clone(), input.theme.muted)
        } else if input.masked {
            (
                SharedString::from("•".repeat(content.chars().count())),
                style.color,
            )
        } else {
            (content, style.color)
        };

        let run = TextRun {
            len: display_text.len(),
            font: style.font(),
            color: text_color,
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let runs = if let Some(marked_range) = input.marked_range.as_ref().filter(|_| !input.masked)
        {
            vec![
                TextRun {
                    len: marked_range.start,
                    ..run.clone()
                },
                TextRun {
                    len: marked_range.end - marked_range.start,
                    underline: Some(UnderlineStyle {
                        color: Some(run.color),
                        thickness: px(1.0),
                        wavy: false,
                    }),
                    ..run.clone()
                },
                TextRun {
                    len: display_text.len() - marked_range.end,
                    ..run
                },
            ]
            .into_iter()
            .filter(|run| run.len > 0)
            .collect()
        } else {
            vec![run]
        };

        let font_size = style.font_size.to_pixels(window.rem_size());
        let line = window
            .text_system()
            .shape_line(display_text, font_size, &runs, None);

        let cursor_pos = line.x_for_index(cursor);
        let max_scroll = (line.width - bounds.size.width + px(2.)).max(px(0.));
        let scroll = input
            .scroll
            .min(cursor_pos)
            .max(cursor_pos - bounds.size.width + px(2.))
            .clamp(px(0.), max_scroll);
        let left = bounds.left() - scroll;
        let (selection, cursor) = if selected_range.is_empty() {
            (
                None,
                Some(fill(
                    Bounds::new(
                        point(left + cursor_pos, bounds.top()),
                        size(px(2.), bounds.bottom() - bounds.top()),
                    ),
                    input.theme.accent,
                )),
            )
        } else {
            (
                Some(fill(
                    Bounds::from_corners(
                        point(left + line.x_for_index(selected_range.start), bounds.top()),
                        point(left + line.x_for_index(selected_range.end), bounds.bottom()),
                    ),
                    input.theme.accent.opacity(0.27),
                )),
                None,
            )
        };
        PrepaintState {
            scroll,
            line: Some(line),
            cursor,
            selection,
        }
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let focus_handle = self.input.read(cx).focus_handle.clone();
        window.handle_input(
            &focus_handle,
            ElementInputHandler::new(bounds, self.input.clone()),
            cx,
        );
        if let Some(selection) = prepaint.selection.take() {
            window.paint_quad(selection)
        }
        let line = prepaint.line.take().unwrap();
        line.paint(
            bounds.origin - point(prepaint.scroll, px(0.)),
            window.line_height(),
            gpui::TextAlign::Left,
            None,
            window,
            cx,
        )
        .unwrap();

        if focus_handle.is_focused(window)
            && let Some(cursor) = prepaint.cursor.take()
        {
            window.paint_quad(cursor);
        }

        self.input.update(cx, |input, _cx| {
            input.scroll = prepaint.scroll;
            input.last_layout = Some(line);
            input.last_bounds = Some(bounds);
        });
    }
}

impl Render for TextInput {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .key_context("TextInput")
            .on_action(cx.listener(|_, _: &Submit, _, cx| cx.emit(InputEvent::Submit)))
            .on_action(cx.listener(|_, _: &Escape, _, cx| cx.emit(InputEvent::Escape)))
            .track_focus(&self.focus_handle(cx))
            .cursor(CursorStyle::IBeam)
            .on_action(cx.listener(Self::backspace))
            .on_action(cx.listener(Self::delete))
            .on_action(cx.listener(Self::left))
            .on_action(cx.listener(Self::right))
            .on_action(cx.listener(Self::select_left))
            .on_action(cx.listener(Self::select_right))
            .on_action(cx.listener(Self::select_all))
            .on_action(cx.listener(|s, _: &Deselect, w, cx| s.move_to(s.cursor_offset(), w, cx)))
            .on_action(cx.listener(|s, _: &WordLeft, w, cx| {
                s.move_to(word_left(&s.content, s.cursor_offset()), w, cx)
            }))
            .on_action(cx.listener(|s, _: &WordRight, w, cx| {
                s.move_to(word_right(&s.content, s.cursor_offset()), w, cx)
            }))
            .on_action(cx.listener(|s, _: &SelectWordLeft, w, cx| {
                s.select_to(word_left(&s.content, s.cursor_offset()), w, cx)
            }))
            .on_action(cx.listener(|s, _: &SelectWordRight, w, cx| {
                s.select_to(word_right(&s.content, s.cursor_offset()), w, cx)
            }))
            .on_action(cx.listener(|s, _: &SelectHome, w, cx| s.select_to(0, w, cx)))
            .on_action(cx.listener(|s, _: &SelectEnd, w, cx| s.select_to(s.content.len(), w, cx)))
            .on_action(cx.listener(|s, _: &DeleteWordLeft, w, cx| s.erase_word(true, w, cx)))
            .on_action(cx.listener(|s, _: &DeleteWordRight, w, cx| s.erase_word(false, w, cx)))
            .on_action(cx.listener(|s, _: &ClearLine, w, cx| s.erase(0..s.content.len(), w, cx)))
            .on_action(
                cx.listener(|s, _: &DeleteToStart, w, cx| s.erase(0..s.cursor_offset(), w, cx)),
            )
            .on_action(cx.listener(|s, _: &DeleteToEnd, w, cx| {
                s.erase(s.cursor_offset()..s.content.len(), w, cx)
            }))
            .on_action(cx.listener(|s, _: &Undo, w, cx| s.history(true, w, cx)))
            .on_action(cx.listener(|s, _: &Redo, w, cx| s.history(false, w, cx)))
            .on_action(cx.listener(Self::home))
            .on_action(cx.listener(Self::end))
            .on_action(cx.listener(Self::show_character_palette))
            .on_action(cx.listener(Self::paste))
            .on_action(cx.listener(|s, _: &PasteSelection, w, cx| {
                #[cfg(target_os = "linux")]
                s.paste_item(cx.read_from_primary(), w, cx);
                #[cfg(not(target_os = "linux"))]
                let _ = (s, w, cx);
            }))
            .on_action(cx.listener(Self::cut))
            .on_action(cx.listener(Self::copy))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .w_full()
            .min_w_0()
            .h(px(38.))
            .items_center()
            .text_size(px(14.))
            .text_color(self.theme.ink)
            .line_height(px(20.))
            .when(!self.borderless, |el| {
                el.bg(self.theme.well)
                    .rounded(px(10.))
                    .border_1()
                    .border_color(if self.focus_handle.is_focused(window) {
                        self.theme.accent
                    } else {
                        self.theme.line
                    })
                    .px(px(11.))
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .child(TextElement { input: cx.entity() }),
            )
    }
}
impl Focusable for TextInput {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn word_commands_use_utf8_offsets_and_skip_separators() {
        let text = "été,  Москва / 猫";
        let start = text.find('М').unwrap();
        let end = text.find(" /").unwrap();
        assert_eq!(word_left(text, start), 0);
        assert_eq!(word_right(text, 0), start);
        assert_eq!(word_end(text, "été".len()), end);
        assert_eq!(word_left(text, end), start);
        assert_eq!(word_right(text, start + 2), text.find('猫').unwrap());
        assert_eq!(word_end(text, end), text.len());
        assert_eq!(word_right(text, text.len()), text.len());
        assert_eq!(word_left(text, 0), 0);
        assert_eq!(word_end("a\u{301}b ", 0), 4);
    }
}
