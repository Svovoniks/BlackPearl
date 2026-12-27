//! Shared caption behavior for the library and the player.
use gpui::{Div, Window, prelude::*};

pub fn titlebar(area: Div) -> Div {
    // Windows moves, restores on drag, snaps and handles double clicks
    // through WM_NCHITTEST. start_window_move is a no-op on that backend.
    #[cfg(windows)]
    return area.window_control_area(gpui::WindowControlArea::Drag);

    #[cfg(not(windows))]
    area.on_mouse_down(gpui::MouseButton::Left, |event, window, _| {
        if event.click_count == 2 {
            toggle_maximize(window);
        } else {
            window.start_window_move();
        }
    })
}

pub fn toggle_maximize(window: &Window) {
    // GPUI 0.3's Windows zoom only requests SW_MAXIMIZE. Restore the
    // saved normal placement without forcing synchronous window messages.
    #[cfg(windows)]
    if window.is_maximized() {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        use windows::Win32::{
            Foundation::HWND,
            UI::WindowsAndMessaging::{SW_RESTORE, ShowWindowAsync},
        };
        if let Ok(handle) = HasWindowHandle::window_handle(window)
            && let RawWindowHandle::Win32(win) = handle.as_raw()
        {
            // SAFETY: the borrowed live GPUI window owns this HWND.
            let _ = unsafe { ShowWindowAsync(HWND(win.hwnd.get() as *mut _), SW_RESTORE) };
        }
        return;
    }
    window.zoom_window();
}

// Wayland allocates a buffer with round(logical * scale) pixels. GPUI
// rounds a half-pixel layout boundary toward zero instead. Match the buffer
// at the root, or a transparent final row/column can expose the desktop.
pub fn fill_surface(root: Div, window: &Window) -> Div {
    if cfg!(target_os = "linux") {
        let scale = window.scale_factor();
        let size = window.viewport_size().map(|n| surface_extent(n, scale));
        root.w(size.width).h(size.height)
    } else {
        root.size_full()
    }
}

fn surface_extent(logical: gpui::Pixels, scale: f32) -> gpui::Pixels {
    gpui::px((f32::from(logical) * scale).round() / scale)
}

#[test]
fn surface_edges_cover_the_fractional_scale_buffer() {
    for scale in [1., 1.2, 1.25, 1.5, 1.65, 1.75, 2.] {
        for dip in 600..=1920 {
            let logical = gpui::px(dip as f32);
            let edge = f32::from(surface_extent(logical, scale)) * scale;
            let painted = (edge - 0.5).ceil();
            assert_eq!(painted, (dip as f32 * scale).round(), "{dip} at {scale}");
        }
    }
}
