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
        use windows::Win32::UI::WindowsAndMessaging::{SW_RESTORE, ShowWindowAsync};
        if let Some(hwnd) = hwnd(window) {
            // SAFETY: the borrowed live GPUI window owns this HWND.
            let _ = unsafe { ShowWindowAsync(hwnd, SW_RESTORE) };
        }
        return;
    }
    window.zoom_window();
}

#[cfg(windows)]
fn hwnd(window: &Window) -> Option<windows::Win32::Foundation::HWND> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let RawWindowHandle::Win32(win) = HasWindowHandle::window_handle(window).ok()?.as_raw() else {
        return None;
    };
    Some(windows::Win32::Foundation::HWND(win.hwnd.get() as *mut _))
}

// A caption over the whole video intercepts clicks on the floating PiP
// buttons on Windows. Let GPUI pick the target first, then initiate a native
// move only for presses that reached the uncovered video.
pub fn move_video_window(window: &Window) {
    #[cfg(not(windows))]
    window.start_window_move();

    #[cfg(windows)]
    {
        use windows::Win32::UI::WindowsAndMessaging::{HTCAPTION, SC_MOVE};
        post_window_command(window, SC_MOVE | HTCAPTION);
    }
}

pub fn resize_window(window: &Window, edge: gpui::ResizeEdge) {
    #[cfg(not(windows))]
    window.start_window_resize(edge);

    // GPUI's Windows backend leaves start_window_resize empty. Inside
    // the client area Windows needs an explicit sizing command.
    #[cfg(windows)]
    {
        use gpui::ResizeEdge::*;
        use windows::Win32::UI::WindowsAndMessaging::{
            SC_SIZE, WMSZ_BOTTOM, WMSZ_BOTTOMLEFT, WMSZ_BOTTOMRIGHT, WMSZ_LEFT, WMSZ_RIGHT,
            WMSZ_TOP, WMSZ_TOPLEFT, WMSZ_TOPRIGHT,
        };
        let direction = match edge {
            TopLeft => WMSZ_TOPLEFT,
            Top => WMSZ_TOP,
            TopRight => WMSZ_TOPRIGHT,
            Left => WMSZ_LEFT,
            Right => WMSZ_RIGHT,
            BottomLeft => WMSZ_BOTTOMLEFT,
            Bottom => WMSZ_BOTTOM,
            BottomRight => WMSZ_BOTTOMRIGHT,
        };
        post_window_command(window, SC_SIZE | direction);
    }
}

#[cfg(windows)]
fn post_window_command(window: &Window, command: u32) {
    if let Some(hwnd) = hwnd(window) {
        use windows::Win32::{
            Foundation::{LPARAM, WPARAM},
            UI::{
                Input::KeyboardAndMouse::ReleaseCapture,
                WindowsAndMessaging::{GetMessagePos, PostMessageW, WM_SYSCOMMAND},
            },
        };
        // SAFETY: GPUI captures this window on mouse down. Release that
        // capture and post the command so the native modal loop runs only
        // after the GPUI input callback returns. No pointers are passed.
        unsafe {
            let position = GetMessagePos();
            let _ = ReleaseCapture();
            let _ = PostMessageW(
                Some(hwnd),
                WM_SYSCOMMAND,
                WPARAM(command as usize),
                LPARAM(position as isize),
            );
        }
    }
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
