//! Picture in picture follows the decoded video's display aspect, not the
//! viewport-sized image that mpv sends to the renderer (which can be padded).
use super::*;
use gpui::{Pixels, point};

impl Player {
    pub(super) fn pip_ratio(&self) -> f32 {
        self.state.aspect.unwrap_or(16. / 9.).clamp(0.1, 10.)
    }

    pub(super) fn refresh_pip_aspect(&mut self, cx: &mut Context<Self>) {
        let Some(pip) = self.pip else { return };
        let aspect = self.pip_ratio();
        if (self.pip_aspect - aspect).abs() < 0.01 {
            return;
        }
        self.pip_aspect = aspect;
        cx.defer(move |cx| {
            let _ = pip.update(cx, |_, window, cx| {
                let work = window
                    .display(cx)
                    .map(|d| d.visible_bounds())
                    .unwrap_or_else(|| window.bounds());
                let bounds = fit(Some(window.bounds()), work, aspect);
                set_hints(window, aspect, Some(bounds.origin));
                window.resize(bounds.size);
            });
        });
    }
}

pub(super) fn fit(
    last: Option<Bounds<Pixels>>,
    work: Bounds<Pixels>,
    ratio: f32,
) -> Bounds<Pixels> {
    let old = last
        .filter(|b| work.contains(&b.center()))
        .unwrap_or_else(|| {
            Bounds::new(
                point(work.right() - px(504.), work.bottom() - px(294.)),
                size(px(480.), px(270.)),
            )
        });
    // Preserve area on ratio changes and keep the nearest corner stationary.
    let area = f32::from(old.size.width) * f32::from(old.size.height);
    let width = (area * ratio)
        .sqrt()
        .max(135. * ratio.max(1.))
        .min(f32::from(work.size.width))
        .min(f32::from(work.size.height) * ratio);
    let dims = size(px(width.round()), px((width / ratio).round()));
    let x = if old.center().x > work.center().x {
        old.right() - dims.width
    } else {
        old.origin.x
    };
    let y = if old.center().y > work.center().y {
        old.bottom() - dims.height
    } else {
        old.origin.y
    };
    let origin = point(
        x.min(work.right() - dims.width).max(work.origin.x),
        y.min(work.bottom() - dims.height).max(work.origin.y),
    );
    Bounds::new(origin, dims)
}

#[cfg(target_os = "linux")]
pub(super) fn set_hints(window: &Window, ratio: f32, origin: Option<gpui::Point<Pixels>>) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use x11rb::{
        properties::{AspectRatio, WmSizeHints},
        protocol::xproto::{ClientMessageEvent, ConfigureWindowAux, ConnectionExt, EventMask},
    };
    let Ok(handle) = HasWindowHandle::window_handle(window) else {
        return;
    };
    // Wayland compositors manage the floating window and its placement.
    let RawWindowHandle::Xcb(xcb) = handle.as_raw() else {
        return;
    };
    let id = xcb.window.get();
    let apply = || -> anyhow::Result<()> {
        let (conn, _) = x11rb::connect(None)?;
        let root = conn.get_geometry(id)?.reply()?.root;
        let mut hints = WmSizeHints::get_normal_hints(&conn, id)?
            .reply()?
            .unwrap_or_default();
        // Recover common exact ratios such as 4:3 and 16:9 before setting
        // equal minimum and maximum aspect constraints on the X11 window.
        let denominator = (1..=1000)
            .find(|&d| {
                let n = ratio * d as f32;
                (n - n.round()).abs() < 0.001
            })
            .unwrap_or(10000);
        let aspect = AspectRatio::new((ratio * denominator as f32).round() as i32, denominator);
        hints.aspect = Some((aspect, aspect));
        hints.base_size = Some((0, 0));
        let scale = window.scale_factor();
        let min = (135. * scale).ceil() as i32;
        hints.min_size = Some((min, min));
        hints.set_normal_hints(&conn, id)?.check()?;
        if let Some(origin) = origin {
            // Window::resize changes only the size. A portrait clip after a
            // landscape clip could otherwise place its bottom off screen.
            let point = origin.map(|v| (f32::from(v) * scale).round() as i32);
            let position = ConfigureWindowAux::new().x(point.x).y(point.y);
            conn.configure_window(id, &position)?.check()?;
        }
        let state = conn.intern_atom(false, b"_NET_WM_STATE")?.reply()?.atom;
        let above = conn
            .intern_atom(false, b"_NET_WM_STATE_ABOVE")?
            .reply()?
            .atom;
        let skip = conn
            .intern_atom(false, b"_NET_WM_STATE_SKIP_TASKBAR")?
            .reply()?
            .atom;
        let event = ClientMessageEvent::new(32, id, state, [1, above, skip, 1, 0]);
        conn.send_event(
            false,
            root,
            EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
            event,
        )?
        .check()?;
        Ok(())
    };
    if let Err(error) = apply() {
        eprintln!("Could not set picture-in-picture window hints: {error}");
    }
}

#[cfg(windows)]
pub(super) fn set_hints(window: &Window, ratio: f32, origin: Option<gpui::Point<Pixels>>) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let Ok(handle) = HasWindowHandle::window_handle(window) else {
        return;
    };
    let RawWindowHandle::Win32(win) = handle.as_raw() else {
        return;
    };
    // SAFETY: GPUI owns the HWND on this thread. The subclass stores the
    // aspect as value bits and has no reference into the player or window.
    unsafe {
        let hwnd = win.hwnd.get();
        // HWND_TOPMOST, SWP_NOSIZE | SWP_NOACTIVATE. Keep the current
        // position at creation, then re-anchor when the video shape changes.
        if let Some(origin) = origin {
            let point = origin.map(|v| (f32::from(v) * window.scale_factor()).round() as i32);
            SetWindowPos(hwnd, -1, point.x, point.y, 0, 0, 0x11);
        } else {
            SetWindowPos(hwnd, -1, 0, 0, 0, 0, 0x13);
        }
        SetWindowSubclass(hwnd, sizing, 1, ratio.to_bits() as usize);
    }
}

#[cfg(windows)]
type Subclass = unsafe extern "system" fn(isize, u32, usize, isize, usize, usize) -> isize;

#[cfg(windows)]
#[link(name = "user32")]
unsafe extern "system" {
    fn SetWindowPos(hwnd: isize, after: isize, x: i32, y: i32, w: i32, h: i32, flags: u32) -> i32;
}
#[cfg(windows)]
#[link(name = "comctl32")]
unsafe extern "system" {
    fn SetWindowSubclass(hwnd: isize, callback: Subclass, id: usize, data: usize) -> i32;
    fn RemoveWindowSubclass(hwnd: isize, callback: Subclass, id: usize) -> i32;
    fn DefSubclassProc(hwnd: isize, msg: u32, w: usize, l: isize) -> isize;
}

#[cfg(windows)]
unsafe extern "system" fn sizing(
    hwnd: isize,
    msg: u32,
    edge: usize,
    rect: isize,
    id: usize,
    data: usize,
) -> isize {
    if msg == 0x214 && rect != 0 {
        // WM_SIZING
        // SAFETY: WM_SIZING gives a writable RECT for this callback only.
        let bounds = unsafe { &mut *(rect as *mut [i32; 4]) };
        constrain(bounds, edge, f32::from_bits(data as u32));
        return 1;
    }
    // SAFETY: Called as the subclass registered above on the HWND's thread.
    unsafe {
        if msg == 0x82 {
            RemoveWindowSubclass(hwnd, sizing, id);
        } // WM_NCDESTROY
        DefSubclassProc(hwnd, msg, edge, rect)
    }
}

#[cfg(any(windows, test))]
fn constrain(rect: &mut [i32; 4], edge: usize, ratio: f32) {
    let [left, top, right, bottom] = *rect;
    let w = (right - left) as f32;
    let h = (bottom - top) as f32;
    // WMSZ_TOP and BOTTOM lead with height. At corners, use the larger
    // proposed change and preserve the edge opposite the drag.
    if matches!(edge, 3 | 6) || (matches!(edge, 4 | 5 | 7 | 8) && h * ratio > w) {
        let fitted = (h * ratio).round() as i32;
        if matches!(edge, 4 | 7) {
            rect[0] = right - fitted;
        } else {
            rect[2] = left + fitted;
        }
    } else {
        let fitted = (w / ratio).round() as i32;
        if matches!(edge, 3..=5) {
            rect[1] = bottom - fitted;
        } else {
            rect[3] = top + fitted;
        }
    }
}

#[cfg(not(any(target_os = "linux", windows)))]
pub(super) fn set_hints(_: &Window, _: f32, _: Option<gpui::Point<Pixels>>) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reopens_in_the_same_corner_and_refits_portrait_video() {
        let work = Bounds::new(point(px(-1920.), px(0.)), size(px(1920.), px(1040.)));
        let initial = fit(None, work, 16. / 9.);
        assert_eq!(initial.size, size(px(480.), px(270.)));
        let portrait = fit(Some(initial), work, 9. / 16.);
        assert_eq!(portrait.size, size(px(270.), px(480.)));
        assert_eq!(initial.bottom(), portrait.bottom());
        assert_eq!(initial.right(), portrait.right());
        assert_eq!(initial, fit(Some(portrait), work, 16. / 9.));
    }

    #[test]
    fn every_resize_edge_preserves_aspect_and_anchors_the_opposite_corner() {
        for edge in 1..=8 {
            for (w, h) in [(400, 400), (800, 200)] {
                let mut rect = [10, 30, 10 + w, 30 + h];
                constrain(&mut rect, edge, 2.);
                assert_eq!(rect[2] - rect[0], 2 * (rect[3] - rect[1]));
                if matches!(edge, 1 | 4 | 7) {
                    assert_eq!(rect[2], 10 + w);
                } else {
                    assert_eq!(rect[0], 10);
                }
                if matches!(edge, 3..=5) {
                    assert_eq!(rect[3], 30 + h);
                } else {
                    assert_eq!(rect[1], 30);
                }
            }
        }
    }
}
