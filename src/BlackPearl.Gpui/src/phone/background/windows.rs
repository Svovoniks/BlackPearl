//! Native notification icon without a GPUI renderer or a visible window.
use super::{Action, Command, Path, Result, env};
use std::{cell::Cell, os::windows::process::CommandExt, ptr};

pub(super) fn register(exe: &Path, wanted: bool) -> Result<()> {
    // Preserve the sign-in registration owned by the BlackPearl installer.
    let key = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
    let name = if cfg!(feature = "stable-desktop") {
        "BlackPearl phone access"
    } else {
        "BlackPearl GPUI phone access"
    };
    let windows =
        env::var_os("SystemRoot").ok_or_else(|| anyhow::anyhow!("No Windows directory"))?;
    let program = Path::new(&windows).join(r"System32\reg.exe");
    let mut command = Command::new(program);
    command.creation_flags(0x08000000);
    if wanted {
        let path = exe
            .to_str()
            .ok_or_else(|| anyhow::anyhow!("Invalid application path"))?;
        command.args([
            "add",
            key,
            "/v",
            name,
            "/t",
            "REG_SZ",
            "/d",
            &format!("\"{path}\" --phone-host --signed-in"),
            "/f",
        ]);
    } else {
        command.args(["delete", key, "/v", name, "/f"]);
    }
    let status = command.output()?.status;
    anyhow::ensure!(
        !wanted || status.success(),
        "Could not enable phone startup"
    );
    Ok(())
}

#[repr(C)]
struct Class {
    style: u32,
    procedure: unsafe extern "system" fn(isize, u32, usize, isize) -> isize,
    class_extra: i32,
    window_extra: i32,
    module: isize,
    icon: isize,
    cursor: isize,
    background: isize,
    menu: *const u16,
    name: *const u16,
}
#[repr(C)]
struct Message {
    window: isize,
    message: u32,
    w: usize,
    l: isize,
    time: u32,
    x: i32,
    y: i32,
    private: u32,
}
#[repr(C)]
struct Icon {
    size: u32,
    window: isize,
    id: u32,
    flags: u32,
    callback: u32,
    icon: isize,
    tip: [u16; 128],
    state: u32,
    mask: u32,
    info: [u16; 256],
    version: u32,
    title: [u16; 64],
    info_flags: u32,
    guid: [u8; 16],
    balloon: isize,
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetModuleHandleW(name: *const u16) -> isize;
}
#[link(name = "shell32")]
unsafe extern "system" {
    fn Shell_NotifyIconW(action: u32, data: *const Icon) -> i32;
}
#[link(name = "user32")]
unsafe extern "system" {
    fn RegisterClassW(class: *const Class) -> u16;
    fn CreateWindowExW(
        ex: u32,
        class: *const u16,
        title: *const u16,
        style: u32,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        parent: isize,
        menu: isize,
        module: isize,
        param: isize,
    ) -> isize;
    fn DestroyWindow(window: isize) -> i32;
    fn DefWindowProcW(window: isize, msg: u32, w: usize, l: isize) -> isize;
    fn PeekMessageW(msg: *mut Message, window: isize, low: u32, high: u32, remove: u32) -> i32;
    fn DispatchMessageW(msg: *const Message) -> isize;
    fn LoadIconW(module: isize, id: *const u16) -> isize;
    fn CreatePopupMenu() -> isize;
    fn AppendMenuW(menu: isize, flags: u32, id: usize, name: *const u16) -> i32;
    fn SetMenuDefaultItem(menu: isize, item: u32, by_position: u32) -> i32;
    fn SetForegroundWindow(window: isize) -> i32;
    fn TrackPopupMenuEx(
        menu: isize,
        flags: u32,
        x: i32,
        y: i32,
        window: isize,
        params: isize,
    ) -> i32;
    fn DestroyMenu(menu: isize) -> i32;
    fn PostMessageW(window: isize, msg: u32, w: usize, l: isize) -> i32;
    fn RegisterWindowMessageW(name: *const u16) -> u32;
}

thread_local! {
    static NEXT:Cell<Option<Action>>=const{Cell::new(None)};
    static TASKBAR:Cell<u32>=const{Cell::new(0)};
    static RESTORE:Cell<bool>=const{Cell::new(false)};
}
const CALLBACK: u32 = 0x8001;
fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}
fn copy(dst: &mut [u16], text: &str) {
    let n = dst.len() - 1;
    dst.fill(0);
    for (out, ch) in dst[..n].iter_mut().zip(text.encode_utf16()) {
        *out = ch;
    }
}
unsafe extern "system" fn callback(hwnd: isize, msg: u32, w: usize, l: isize) -> isize {
    // SAFETY: Invoked on the window thread by User32. Handles are borrowed
    // for the dispatch and temporary strings live through each synchronous call.
    unsafe {
        match msg {
            CALLBACK => {
                match l as u16 {
                    0x400 | 0x401 => NEXT.set(Some(Action::Open)),
                    0x7b => {
                        let menu = CreatePopupMenu();
                        if menu != 0 {
                            AppendMenuW(
                                menu,
                                1,
                                0,
                                wide("Your phone can browse and watch this PC's library").as_ptr(),
                            );
                            AppendMenuW(menu, 0x800, 0, ptr::null());
                            AppendMenuW(menu, 0, 1, wide("Open BlackPearl").as_ptr());
                            AppendMenuW(
                                menu,
                                0,
                                2,
                                wide("Turn off while BlackPearl is closed").as_ptr(),
                            );
                            SetMenuDefaultItem(menu, 1, 0);
                            SetForegroundWindow(hwnd);
                            let selection = TrackPopupMenuEx(
                                menu,
                                0x102,
                                w as i16 as i32,
                                (w >> 16) as i16 as i32,
                                hwnd,
                                0,
                            );
                            PostMessageW(hwnd, 0, 0, 0);
                            DestroyMenu(menu);
                            match selection {
                                1 => NEXT.set(Some(Action::Open)),
                                2 => NEXT.set(Some(Action::Disable)),
                                _ => (),
                            }
                        }
                    }
                    _ => (),
                }
                0
            }
            0x11 => 1,
            0x10 | 0x16 if msg == 0x10 || w != 0 => {
                NEXT.set(Some(Action::Quit));
                0
            }
            n if n != 0 && n == TASKBAR.get() => {
                RESTORE.set(true);
                0
            }
            _ => DefWindowProcW(hwnd, msg, w, l),
        }
    }
}

pub(super) struct Tray {
    hwnd: isize,
    icon: isize,
    count: Cell<usize>,
}
impl Tray {
    pub fn new(intro: bool) -> Result<Self> {
        // SAFETY: Both strings outlive registration/creation. The hidden
        // top-level window receives session-end and Explorer restart messages.
        unsafe {
            let module = GetModuleHandleW(ptr::null());
            // Inno Setup requests shutdown by window title before replacing the executable.
            let name = wide(if cfg!(feature = "stable-desktop") {
                "BlackPearl phone access"
            } else {
                "BlackPearl-GPUI-PhoneHost"
            });
            let class = Class {
                style: 0,
                procedure: callback,
                class_extra: 0,
                window_extra: 0,
                module,
                icon: 0,
                cursor: 0,
                background: 0,
                menu: ptr::null(),
                name: name.as_ptr(),
            };
            anyhow::ensure!(
                RegisterClassW(&class) != 0,
                "Cannot register the phone window"
            );
            let hwnd = CreateWindowExW(
                0,
                name.as_ptr(),
                name.as_ptr(),
                0,
                0,
                0,
                0,
                0,
                0,
                0,
                module,
                0,
            );
            anyhow::ensure!(hwnd != 0, "Cannot create the phone window");
            TASKBAR.set(RegisterWindowMessageW(wide("TaskbarCreated").as_ptr()));
            let tray = Self {
                hwnd,
                icon: LoadIconW(module, 1usize as *const u16),
                count: Cell::new(0),
            };
            anyhow::ensure!(tray.icon != 0 && tray.add(), "Cannot create the phone icon");
            if intro {
                let mut icon = tray.data();
                icon.flags = 0x10;
                copy(&mut icon.title, "Your phone can still reach BlackPearl");
                copy(
                    &mut icon.info,
                    "Your phone can browse and watch this PC's library while BlackPearl is closed. Right-click this icon to turn that off.",
                );
                icon.info_flags = 4;
                Shell_NotifyIconW(1, &icon);
            }
            Ok(tray)
        }
    }
    fn data(&self) -> Icon {
        // All fields of NOTIFYICONDATAW are integer values or fixed arrays.
        let mut data: Icon = unsafe { std::mem::zeroed() };
        data.size = std::mem::size_of::<Icon>() as u32;
        data.window = self.hwnd;
        data.id = 1;
        data.flags = 0x87;
        data.callback = CALLBACK;
        data.icon = self.icon;
        let text = match self.count.get() {
            0 => "BlackPearl: your phone can reach this PC's library".to_string(),
            1 => "BlackPearl: 1 device connected".to_string(),
            n => format!("BlackPearl: {n} devices connected"),
        };
        copy(&mut data.tip, &text);
        data
    }
    fn add(&self) -> bool {
        let mut data = self.data();
        // SAFETY: Shell32 copies the structure during the call.
        unsafe {
            if Shell_NotifyIconW(0, &data) == 0 {
                return false;
            }
            data.version = 4;
            Shell_NotifyIconW(4, &data) != 0
        }
    }
    pub fn poll(&self, count: usize) -> Option<Action> {
        // SAFETY: PeekMessage initializes the message prior to dispatch.
        unsafe {
            let mut msg: Message = std::mem::zeroed();
            while PeekMessageW(&mut msg, 0, 0, 0, 1) != 0 {
                DispatchMessageW(&msg);
            }
            if RESTORE.replace(false) && !self.add() {
                return Some(Action::Quit);
            }
            if count != self.count.replace(count) {
                Shell_NotifyIconW(1, &self.data());
            }
        }
        NEXT.take()
    }
}
impl Drop for Tray {
    fn drop(&mut self) {
        // LoadIconW returns a shared resource, so only the window is owned.
        unsafe {
            Shell_NotifyIconW(2, &self.data());
            DestroyWindow(self.hwnd);
        }
    }
}
