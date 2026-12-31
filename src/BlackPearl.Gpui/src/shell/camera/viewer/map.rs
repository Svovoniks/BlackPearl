//! One preview entity per open file. Changing photos or closing Info drops
//! the entity, cancels outstanding work and releases its GPU image.
mod expanded;
mod tiles;
use super::{info::Location, *};
use crate::theme::hint;
use expanded::Expanded;

#[derive(Default)]
enum State {
    #[default]
    Waiting,
    Loading,
    Ready(Arc<RenderImage>),
    Failed,
}

pub(super) struct Map {
    location: Location,
    origin: (i64, i64),
    root: PathBuf,
    state: State,
    focus: FocusHandle,
    trigger: FocusHandle,
    pub(super) expanded: Option<Entity<Expanded>>,
    cancelled: Arc<AtomicBool>,
}

impl Map {
    pub(super) fn create(
        location: Location,
        library: &Library,
        cx: &mut App,
    ) -> Option<Entity<Self>> {
        let origin = tiles::origin(location)?;
        Some(cx.new(|cx: &mut Context<Self>| {
            cx.on_release(|map, cx| {
                map.cancelled.store(true, Ordering::Relaxed);
                if let State::Ready(frame) = std::mem::take(&mut map.state) {
                    cx.drop_image(frame, None);
                }
            })
            .detach();
            Self {
                location,
                origin,
                root: library.root.clone(),
                state: State::Waiting,
                focus: cx.focus_handle(),
                trigger: cx.focus_handle().tab_stop(true),
                expanded: None,
                cancelled: Arc::default(),
            }
        }))
    }

    fn expand(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let owner = cx.weak_entity();
        self.expanded =
            Some(cx.new(|cx| Expanded::new(owner, self.location, self.root.clone(), window, cx)));
        cx.notify();
    }

    fn collapse(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.expanded = None;
        window.focus(&self.trigger, cx);
        cx.notify();
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        if !matches!(self.state, State::Waiting | State::Failed) {
            return;
        }
        self.state = State::Loading;
        let origin = self.origin;
        let root = self.root.clone();
        let cancelled = self.cancelled.clone();
        let executor = cx.background_executor().clone();
        cx.spawn(async move |this, cx| {
            // Avoid requesting places the user just passes while holding an arrow key.
            executor.timer(Duration::from_millis(250)).await;
            if cancelled.load(Ordering::Relaxed) {
                return;
            }
            let pixels = executor
                .spawn(async move { tiles::load(&root, origin, &cancelled) })
                .await;
            let _ = this.update(cx, |map, cx| {
                map.state = match pixels {
                    Some(pixels) => {
                        State::Ready(Arc::new(RenderImage::new([image::Frame::new(pixels)])))
                    }
                    None => State::Failed,
                };
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
}

impl Render for Map {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = Theme::new("", false);
        let area = div()
            .relative()
            .w_full()
            .h(px(160.))
            .flex_none()
            .rounded(px(10.))
            .bg(t.well)
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .text_color(t.muted)
            .text_size(px(13.));
        let area = match &self.state {
            State::Waiting | State::Loading => {
                let this = cx.weak_entity();
                area.child("Loading map…")
                    .when(matches!(self.state, State::Waiting), |d| {
                        // Only request the map when it enters the scrolled Info viewport.
                        d.child(
                            canvas(
                                |_, _, _| (),
                                move |bounds, _, window, cx| {
                                    if bounds.intersects(&window.content_mask().bounds) {
                                        cx.defer(move |cx| {
                                            let _ = this.update(cx, |map, cx| map.load(cx));
                                        });
                                    }
                                },
                            )
                            .absolute()
                            .inset_0(),
                        )
                    })
            }
            State::Failed => area.gap(px(10.)).child("Map unavailable").child(
                button("camera-map-retry", t)
                    .text_color(t.ink)
                    .child(icon(0xe72c, 13., t.ink))
                    .child("Try again")
                    .on_click(cx.listener(|map, _, window, cx| {
                        // The retry button can disappear before its first focused frame.
                        window.focus(&map.focus, cx);
                        map.load(cx);
                    })),
            ),
            State::Ready(frame) => area.child(
                button("camera-map", t)
                    .track_focus(&self.trigger)
                    .relative()
                    .size_full()
                    .px_0()
                    .child(
                        img(frame.clone())
                            .absolute()
                            .inset_0()
                            .size_full()
                            .rounded(px(10.)),
                    )
                    .child(marker())
                    .tooltip(hint("Expand map", t))
                    .on_click(cx.listener(|map, _, window, cx| map.expand(window, cx))),
            ),
        };
        // The website arrow is a sibling so it never opens the overlay too.
        let area = area.child(
            website(self.location, t)
                .block_mouse_except_scroll()
                .absolute()
                .top(px(7.))
                .right(px(7.))
                .size(px(28.))
                .rounded(px(7.))
                .bg(rgb(0x202724))
                .text_color(white()),
        );
        // Give the focus rings space inside the scroller's clip, with an
        // opaque surface between the credit text and its focus shadow.
        div()
            .track_focus(&self.focus)
            .tab_stop(false)
            .mx(px(2.))
            .pb(px(6.))
            .child(area)
            .child(div().mt(px(3.)).flex().justify_end().child(credit(t)))
    }
}

fn marker() -> Div {
    div()
        .rounded_full()
        .size(px(18.))
        .bg(rgb(0xd93343))
        .border_color(white())
        .border_2()
        .shadow_md()
}

fn website(Location { lat, lon }: Location, t: Theme) -> Stateful<Div> {
    button("camera-map-website", t)
        .size(px(34.)).px_0().text_size(px(18.)).child("↗")
        .tooltip(hint("Open location in OpenStreetMap", t))
        .on_click(move |_, _, cx| {
            let zoom = tiles::ZOOM;
            cx.open_url(&format!(
                "https://www.openstreetmap.org/?mlat={lat:.7}&mlon={lon:.7}#map={zoom}/{lat:.7}/{lon:.7}"
            ));
        })
}

fn credit(t: Theme) -> Stateful<Div> {
    button("camera-map-credit", t)
        .h(px(24.))
        .px(px(4.))
        .rounded(px(5.))
        .bg(t.surface)
        .text_size(px(12.))
        .text_color(t.muted)
        .child("© OpenStreetMap contributors")
        .on_click(|_, _, cx| cx.open_url("https://www.openstreetmap.org/copyright"))
}
