use super::*;
use crate::phone::Phone;

#[derive(Default)]
pub(super) struct Panel {
    pub(super) status: String,
    active: bool,
    pub(super) home: super::home_network::HomeNetwork,
    address: Option<String>,
    loopback: bool,
    message: Option<String>,
    updates_unavailable: Option<&'static str>,
    devices: Vec<Device>,
}

// Read only the fields displayed in Settings. Pairing secrets and session
// handles stay out of the view. All edits go through the host's transactions.
#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Device {
    id: String,
    name: String,
    last_seen: i64,
    television: bool,
    control_tv: bool,
    #[serde(skip)]
    relayed: Option<bool>,
    #[serde(skip)]
    update: Option<String>,
}

impl Device {
    fn status(&self) -> String {
        match self.relayed {
            Some(true) => "Connected through the relay".into(),
            Some(false) => "Connected".into(),
            None => chrono::DateTime::from_timestamp_millis(self.last_seen)
                .filter(|_| self.last_seen > 0)
                .map(|date| {
                    date.with_timezone(&chrono::Local)
                        .format("Last used %b %d, %Y")
                        .to_string()
                })
                .unwrap_or_else(|| "Offline".to_owned()),
        }
    }
}

impl Settings {
    pub fn set_phone_status(&mut self, phone: &Phone, cx: &mut Context<Self>) {
        self.remote.status = phone.status();
        self.set_home_network(phone.lan_state(), cx);
        self.remote.active = phone.active();
        self.remote.address = phone.tv_address();
        self.remote.loopback = phone.lan_loopback_only();
        self.remote.updates_unavailable = phone.tv_updates_unavailable();
        if self.remote.address.is_none() {
            self.clear_tv_code(cx);
        }
        if !phone.pairing() {
            self.pairing = None;
        }
        if let Ok(devices) = self.library.setting("phoneRemotePhones") {
            self.remote.devices =
                serde_json::from_str(devices.as_deref().unwrap_or("[]")).unwrap_or_default();
            self.remote.devices.retain(|device| !device.id.is_empty());
            self.remote
                .devices
                .sort_by_key(|device| std::cmp::Reverse(device.last_seen));
            for device in &mut self.remote.devices {
                device.relayed = phone.connected(&device.id);
                if device.television {
                    device.update = phone.tv_update_status(&device.id);
                }
            }
        }
        cx.notify();
    }

    pub(super) fn edit_tv_code(&mut self, value: &str, cx: &mut Context<Self>) {
        if value.chars().count() > 48 {
            self.set_field("tvCode", value.chars().take(48).collect(), cx);
        }
        self.remote.message = None;
        cx.notify();
    }

    pub(super) fn clear_tv_code(&mut self, cx: &mut Context<Self>) {
        if !self.fields["tvCode"].read(cx).value().is_empty() {
            self.set_field("tvCode", String::new(), cx);
        }
        self.remote.message = None;
    }

    pub(super) fn submit_tv_code(&mut self, cx: &mut Context<Self>) {
        let code = self.field("tvCode", cx);
        self.clear_tv_code(cx);
        if self.remote.address.is_some() {
            cx.emit(SettingsEvent::EnrollTv(code));
        }
    }

    pub fn tv_message(&mut self, text: &str, cx: &mut Context<Self>) {
        self.remote.message = Some(text.into());
        cx.notify();
    }

    pub(super) fn samsung_tv(&self, cx: &Context<Self>) -> Div {
        let card = self.card().child(
            row()
                .gap(px(12.))
                .flex_wrap()
                .child(title("Samsung TV"))
                .when_some(self.remote.address.clone(), |row, address| {
                    row.child(title(address).text_color(self.theme.accent))
                }),
        );
        if self.remote.address.is_none() {
            return card.child(self.hint(if self.remote.loopback {
                "This build listens only on this PC. Enable home-network access to pair a TV."
            } else {
                "Connect the PC to a private home network and wait for the phone remote to start listening to pair a TV."
            }));
        }
        card.child(self.hint(
            "Enter this address in BlackPearl on the TV. Scan its code in Mobile → Play on → Pair a TV, or type it below."
        ))
        .child(row().flex_wrap().mt(px(10.)).gap(px(10.))
            .child(self.input("tvCode", 400.))
            .child(self.button("pair-tv", "Pair TV", true, cx, |s, _, cx| {
                s.submit_tv_code(cx);
                Ok(())
            })))
        .when_some(self.remote.message.clone(), |card, text| card.child(self.hint(text).mt(px(6.))))
    }

    pub(super) fn paired_devices(&self, cx: &Context<Self>) -> Div {
        let mut paired = self.card().child(title("Paired phones and TVs"));
        if self.remote.devices.is_empty() {
            return paired.child(self.hint(
                "No phones or TVs yet. Choose Pair a phone and scan the code with BlackPearl Mobile.",
            ));
        }
        for (index, device) in self.remote.devices.iter().enumerate() {
            let id = device.id.clone();
            let mut entry = col().my(px(10.)).child(
                row()
                    .gap(px(8.))
                    .child(
                        col()
                            .flex_1()
                            .child(label_text(device.name.clone()).truncate())
                            .child(self.hint(device.status())),
                    )
                    .child(
                        self.button(("forget", index), "Remove", true, cx, move |_, _, cx| {
                            cx.emit(SettingsEvent::ForgetDevice(id.clone()));
                            Ok(())
                        }),
                    ),
            );
            if device.television {
                let copy = device.id.clone();
                let id = device.id.clone();
                entry = entry
                    .child(
                        row()
                            .mt(px(8.))
                            .gap(px(8.))
                            .flex_wrap()
                            .child(self.button(
                                ("copy-tv", index),
                                "Copy TV update ID",
                                true,
                                cx,
                                move |_, _, cx| {
                                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                                        copy.clone(),
                                    ));
                                    cx.emit(SettingsEvent::Status("TV update ID copied.".into()));
                                    Ok(())
                                },
                            ))
                            .child(self.button(
                                ("check-tv", index),
                                "Check for TV update",
                                self.remote.active && self.remote.updates_unavailable.is_none(),
                                cx,
                                move |_, _, cx| {
                                    cx.emit(SettingsEvent::CheckTvUpdate(id.clone()));
                                    Ok(())
                                },
                            )),
                    )
                    .when_some(
                        device.update.as_deref().or(self.remote.updates_unavailable),
                        |entry, text| entry.child(self.hint(text.to_owned()).mt(px(6.))),
                    );
            }
            let id = device.id.clone();
            paired = paired.child(
                entry.child(
                    self.switch(
                        ("tv-permission", index),
                        if device.television {
                            "Allow watched and Continue watching changes"
                        } else {
                            "Allow pairing and controlling TVs at home"
                        },
                        device.control_tv,
                        self.remote.active,
                        cx,
                        move |_, allowed, cx| {
                            cx.emit(SettingsEvent::AllowTvControl(id.clone(), allowed));
                            Ok(())
                        },
                    )
                    .mt(px(6.)),
                ),
            );
        }
        paired.child(self.hint("Removing a device disconnects it immediately."))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tv_permissions_are_per_device_and_old_records_default_to_off() {
        let mut phone: Device =
            serde_json::from_value(json!({"id":"one","name":"Mobile"})).unwrap();
        assert!(!phone.television && !phone.control_tv);
        assert_eq!(phone.status(), "Offline");
        phone.relayed = Some(true);
        assert_eq!(phone.status(), "Connected through the relay");
        let tv: Device =
            serde_json::from_value(json!({"id":"two","television":true,"controlTv":true})).unwrap();
        assert!(tv.television && tv.control_tv);
    }
}
