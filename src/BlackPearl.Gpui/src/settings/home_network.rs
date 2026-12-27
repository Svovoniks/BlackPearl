use super::*;
use crate::phone::LanState;

#[cfg(windows)]
use crate::phone::firewall;

#[derive(Default)]
pub(super) struct HomeNetwork {
    listener: LanState,
    #[cfg(windows)]
    firewall: Option<firewall::Status>,
    #[cfg(windows)]
    checked: Option<std::time::Instant>,
    #[cfg(windows)]
    reading: bool,
}

impl Settings {
    pub(super) fn set_home_network(&mut self, listener: LanState, _cx: &mut Context<Self>) {
        if self.remote.home.listener != listener {
            self.remote.home.listener = listener;
            #[cfg(windows)]
            {
                self.remote.home.checked = None;
                self.remote.home.firewall = None;
                self.refresh_home_network(_cx);
            }
        }
    }

    // Check once when the listener starts, then only while Profile is visible.
    #[cfg(windows)]
    pub(crate) fn refresh_home_network(&mut self, cx: &mut Context<Self>) {
        let home = &mut self.remote.home;
        let LanState::Listening {
            port,
            loopback: false,
            addresses,
        } = &home.listener
        else {
            return;
        };
        if home.reading
            || home.checked.is_some_and(|when| {
                self.section != Section::Profile || when.elapsed() < Duration::from_secs(10)
            })
        {
            return;
        }
        home.reading = true;
        let (port, address) = (*port, addresses.first().cloned());
        let listener = home.listener.clone();
        let read = cx
            .background_executor()
            .spawn(async move { firewall::read(port, address.as_deref()) });
        cx.spawn(async move |this, cx| {
            let status = read.await;
            let _ = this.update(cx, |s, cx| {
                let home = &mut s.remote.home;
                home.reading = false;
                if home.listener != listener {
                    s.refresh_home_network(cx);
                    return;
                }
                home.checked = Some(std::time::Instant::now());
                if home.firewall.as_ref() != Some(&status) {
                    status.record(port);
                    home.firewall = Some(status);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(super) fn home_network(&self, _cx: &Context<Self>) -> Option<Div> {
        let home = &self.remote.home;
        let text = listener_text(&home.listener)?;
        let panel = col().mt(px(14.)).child(label_text("On your home network"));
        #[cfg(windows)]
        if matches!(
            home.listener,
            LanState::Listening {
                loopback: false,
                ..
            }
        ) {
            let (verdict, show) = firewall::description(home.firewall.as_ref());
            return Some(
                panel
                    .child(self.hint(format!("{text} {verdict}")).mt(px(4.)))
                    .when(show, |panel| {
                        panel.child(row().mt(px(10.)).child(self.button(
                            "phone-firewall",
                            "Firewall settings",
                            true,
                            _cx,
                            |_, _, _| firewall::open_settings(),
                        )))
                    }),
            );
        }
        Some(panel.child(self.hint(text).mt(px(4.))))
    }
}

fn listener_text(listener: &LanState) -> Option<String> {
    Some(match listener {
        LanState::Off => return None,
        LanState::Starting => "Starting home network access…".into(),
        LanState::Waiting => "Waiting for the other BlackPearl window to hand over phone access.".into(),
        LanState::Busy => "Ports 47830 to 47839 are busy. BlackPearl will retry in 30 seconds. Phones can still connect through the room server.".into(),
        LanState::Listening { port, loopback: true, .. } => format!("For testing, this build listens only on this PC at port {port}."),
        LanState::Listening { port, addresses, .. } => match addresses.first() {
            Some(address) => format!("Phones on your home network can try connecting directly to {address}:{port} when the room server is unavailable."),
            None => format!("BlackPearl is listening on port {port}. Waiting for a home network address."),
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn home_network_text_tracks_the_actual_listener() {
        assert!(listener_text(&LanState::Off).is_none());
        assert!(listener_text(&LanState::Busy).unwrap().contains("47839"));
        let status = |loopback, addresses| {
            listener_text(&LanState::Listening {
                port: 47835,
                loopback,
                addresses,
            })
            .unwrap()
        };
        assert!(status(true, vec![]).contains("only on this PC"));
        assert!(status(false, vec![]).contains("Waiting"));
        assert!(status(false, vec!["192.0.2.1".into()]).contains("192.0.2.1:47835"));
    }
}
