//! Development-launch handshake. Linux has no Process.MainWindowHandle.
//! Keep signals beside the dev build so another checkout cannot close this one.
use super::*;

pub(super) fn listen(window: &mut Window, cx: &mut Context<Shell>) {
    if std::env::var_os("BLACKPEARL_DEV_LAUNCH").as_deref() != Some(std::ffi::OsStr::new("1")) {
        return;
    }
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let Some(folder) = exe.parent() else { return };
    let ready = folder.join(format!(".blackpearl-{}.ready", std::process::id()));
    let stop = ready.with_extension("stop");
    let cleanup = ready.clone();
    cx.on_release(move |_, _| {
        let _ = std::fs::remove_file(cleanup);
    })
    .detach();
    window.on_next_frame(move |_, _| {
        if let Err(e) = std::fs::write(ready, b"ready") {
            eprintln!("Cannot signal the launcher: {e}");
        }
    });
    cx.spawn_in(window, async move |this, cx| {
        loop {
            cx.background_executor()
                .timer(Duration::from_millis(300))
                .await;
            if this.upgrade().is_none() {
                break;
            }
            if std::fs::remove_file(&stop).is_ok() {
                let _ = this.update_in(cx, |s, w, cx| {
                    s.shutdown(cx);
                    w.remove_window();
                });
                break;
            }
        }
    })
    .detach();
}
