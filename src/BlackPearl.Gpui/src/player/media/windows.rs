use super::{Request, Snapshot};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::sync::mpsc::Sender;
use windows::{
    Foundation::TypedEventHandler,
    Media::{
        MediaPlaybackStatus as Status, MediaPlaybackType, SystemMediaTransportControls as Controls,
        SystemMediaTransportControlsButton as Button,
        SystemMediaTransportControlsButtonPressedEventArgs as Pressed,
    },
    Win32::{Foundation::HWND, System::WinRT::ISystemMediaTransportControlsInterop},
    core::{Result, factory},
};

pub(super) struct Transport(Option<Session>);
struct Session {
    controls: Controls,
    subscription: i64,
    last: Snapshot,
}
impl Transport {
    pub fn new(window: &impl HasWindowHandle, tx: Sender<Request>) -> Self {
        let Some(RawWindowHandle::Win32(handle)) = window.window_handle().ok().map(|h| h.as_raw())
        else {
            return Self(None);
        };
        let hwnd = HWND(handle.hwnd.get() as *mut std::ffi::c_void);
        Self(Session::new(hwnd, tx).ok())
    }
    pub fn publish(&mut self, state: Snapshot) {
        if let Some(session) = &mut self.0
            && session.update(state).is_err()
        {
            // Loss of the OS transport must not interrupt local playback.
            self.0 = None;
        }
    }
}
impl Session {
    fn new(hwnd: HWND, tx: Sender<Request>) -> Result<Self> {
        let interop = factory::<Controls, ISystemMediaTransportControlsInterop>()?;
        // SAFETY: GPUI supplied the live top-level HWND on its UI thread.
        let controls: Controls = unsafe { interop.GetForWindow(hwnd) }?;
        controls.SetIsEnabled(false)?;
        let handler = TypedEventHandler::<Controls, Pressed>::new(move |_, args| {
            let request = match args.ok()?.Button()? {
                Button::Play => Request::Play(true),
                Button::Pause => Request::Play(false),
                Button::Next => Request::Next,
                Button::Previous => Request::Previous,
                Button::Stop => Request::Stop,
                _ => return Ok(()),
            };
            let _ = tx.send(request);
            Ok(())
        });
        let subscription = controls.ButtonPressed(&handler)?;
        Ok(Self {
            controls,
            subscription,
            last: Snapshot::default(),
        })
    }
    fn update(&mut self, state: Snapshot) -> Result<()> {
        let c = &self.controls;
        let last = &self.last;
        if state.active != last.active || state.can_control != last.can_control {
            c.SetIsPlayEnabled(state.can_control)?;
            c.SetIsPauseEnabled(state.can_control)?;
            c.SetIsStopEnabled(state.can_control)?;
        }
        if state.next != last.next {
            c.SetIsNextEnabled(state.next)?;
        }
        if state.previous != last.previous {
            c.SetIsPreviousEnabled(state.previous)?;
        }
        if state.generation != last.generation
            || state.title != last.title
            || state.album != last.album
            || state.artist != last.artist
            || state.music != last.music
        {
            let display = c.DisplayUpdater()?;
            display.ClearAll()?;
            if state.active {
                if state.music {
                    display.SetType(MediaPlaybackType::Music)?;
                    let music = display.MusicProperties()?;
                    music.SetTitle(&state.title.as_str().into())?;
                    music.SetArtist(&state.artist.as_str().into())?;
                    music.SetAlbumTitle(&state.album.as_str().into())?;
                } else {
                    display.SetType(MediaPlaybackType::Video)?;
                    display
                        .VideoProperties()?
                        .SetTitle(&state.title.as_str().into())?;
                }
            }
            display.Update()?;
        }
        if state.active != last.active || state.playing != last.playing {
            c.SetPlaybackStatus(if !state.active {
                Status::Closed
            } else if state.playing {
                Status::Playing
            } else {
                Status::Paused
            })?;
        }
        if state.active != last.active {
            c.SetIsEnabled(state.active)?;
        }
        self.last = state;
        Ok(())
    }
}
impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.controls.RemoveButtonPressed(self.subscription);
        let _ = self.controls.SetIsEnabled(false);
        let _ = self.controls.SetPlaybackStatus(Status::Closed);
        if let Ok(display) = self.controls.DisplayUpdater() {
            let _ = display.ClearAll();
            let _ = display.Update();
        }
    }
}
