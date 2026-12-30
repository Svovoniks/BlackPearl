use super::*;
use std::{cell::Cell, rc::Rc};

// Bounds come from the rendered pills (including the overflow pill). Even
// changing a language or queue name can move the origin of an open menu.
#[derive(Default)]
pub(crate) struct MenuMotion {
    pub anchors: [Rc<Cell<Option<Bounds<gpui::Pixels>>>>; 6],
    opening: Option<Instant>,
    pub visible_pills: usize,
    reduced: bool,
    height: Rc<Cell<f32>>,
    resize: Cell<Option<Resize>>,
    last: Cell<Option<Card>>,
    closing: Option<(Instant, Card)>,
}

#[derive(Copy, Clone)]
struct Card {
    left: f32,
    width: f32,
    height: f32,
    start_width: f32,
    bottom: f32,
}

#[derive(Copy, Clone)]
struct Resize {
    at: Instant,
    from: f32,
    to: f32,
}

fn ease(t: f32) -> f32 {
    1. - (1. - t.clamp(0., 1.)).powi(3)
}

impl MenuMotion {
    pub fn folded(&self, menu: Menu) -> bool {
        menu as usize >= self.visible_pills
    }
    pub fn open(&mut self, reduced: bool) {
        self.reduced = reduced;
        self.opening = (!reduced).then(Instant::now);
        self.closing = None;
        self.height.set(0.);
        self.resize.set(None);
        self.last.set(None);
    }
    pub fn close(&mut self) {
        if let Some(last) = self.last.take()
            && !self.reduced
        {
            self.closing = Some((Instant::now(), last));
        }
        self.opening = None;
    }
    pub fn folding(&self, window: &Window, panel: impl IntoElement) -> Option<Div> {
        let (at, card) = self.closing?;
        let t = at.elapsed().as_secs_f32() / 0.230;
        if t >= 1. {
            return None;
        }
        window.request_animation_frame();
        let open = if t < 0.5 {
            1. - 4. * t.powi(3)
        } else {
            4. * (1. - t).powi(3)
        };
        // This surface has no listeners or hitbox. A second pill can open
        // immediately, even on the first frame of this one's closing motion.
        Some(
            div()
                .absolute()
                .left(px(card.left))
                .bottom(px(card.bottom))
                .w(px(card.start_width + (card.width - card.start_width) * open))
                .h(px(28. + (card.height - 28.) * open))
                .rounded(px(14.))
                .child(panel)
                .opacity(((1. - t) * 4.).min(1.)),
        )
    }

    pub(super) fn wrap(
        &self,
        content: Stateful<Div>,
        menu: Menu,
        layout: Layout,
        width: f32,
        window: &Window,
        panel: impl IntoElement,
    ) -> Div {
        let origin = if self.folded(menu) { Menu::More } else { menu };
        let anchor = self.anchors[origin as usize].get();
        let left = anchor
            .map_or((layout.width - width) / 2., |bounds| {
                f32::from(bounds.origin.x)
            })
            .clamp(10., (layout.width - width - 10.).max(10.));
        let initial = anchor
            .map_or(96., |bounds| f32::from(bounds.size.width))
            .min(width);
        let elapsed = self.opening.map_or(1., |at| at.elapsed().as_secs_f32());
        // The text is laid out at full width. Reveal it once the edges of
        // the expanding panel are within the content padding.
        let grow = ease(elapsed / 0.230);
        let opacity = ease((elapsed - 0.180) / 0.160);
        let drift = 4. * (1. - ease((elapsed - 0.180) / 0.190));
        if elapsed < 0.370 {
            window.request_animation_frame();
        }
        let target = self.height.get().max(28.);
        let old = self.resize.get();
        let resize = match old {
            Some(h) if h.to != target && elapsed >= 0.340 && !self.reduced => Resize {
                at: Instant::now(),
                from: self.last.get().map_or(h.to, |c| c.height),
                to: target,
            },
            Some(h) if h.to == target => h,
            _ => Resize {
                at: Instant::now(),
                from: target,
                to: target,
            },
        };
        self.resize.set(Some(resize));
        let progress = ease(resize.at.elapsed().as_secs_f32() / 0.26);
        if resize.from != resize.to && progress < 1. {
            window.request_animation_frame();
        }
        let height = resize.from + (resize.to - resize.from) * progress;
        let card = Card {
            left,
            width: initial + (width - initial) * grow,
            height: 28. + (height - 28.) * grow,
            bottom: layout.menu_bottom(),
            start_width: initial,
        };
        self.last.set(Some(card));
        let measured = self.height.clone();
        div()
            .absolute()
            .left(px(card.left))
            .bottom(px(card.bottom))
            .w(px(card.width))
            .h(px(card.height))
            .rounded(px(14.))
            .shadow_lg()
            .child(panel)
            .overflow_hidden()
            .occlude()
            .on_children_prepainted(move |children, window, _| {
                // Measure the content, excluding the absolute glass layer.
                if let Some(bounds) = children.last() {
                    let h = f32::from(bounds.size.height);
                    if h != measured.replace(h) {
                        window.request_animation_frame();
                    }
                }
            })
            .child(
                content
                    .absolute()
                    .bottom(px(-drift))
                    .left_0()
                    .w(px(width))
                    .opacity(opacity),
            )
    }
}
