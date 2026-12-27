use super::*;
use crate::phone::{Phone, TvController, TvInfo};
use std::collections::HashSet;

mod tv_setup;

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
    controller: Option<TvController>,
    saving: HashSet<String>,
    pub(super) wizard: Option<tv_setup::Wizard>,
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
    #[serde(skip)]
    info: TvInfo,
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
        let controller = phone.tv_controller();
        if self.remote.controller != controller {
            self.remote.controller = controller;
            self.remote.saving.clear();
            if self.remote.wizard.take().is_some() {
                self.message(
                    "Phone remote restarted. Reopen Samsung TV setup to continue.",
                    cx,
                );
            }
        }
        if let Some(wizard) = &mut self.remote.wizard {
            wizard.refresh(self.remote.address.as_deref(), cx);
        }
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
                    if let Some(controller) = &self.remote.controller {
                        device.info = controller.info(&device.id);
                    }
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
        if let Some(wizard) = &mut self.remote.wizard {
            wizard.pair_message(text);
        } else {
            self.remote.message = Some(text.into());
        }
        cx.notify();
    }

    fn tv_automatic(&mut self, id: String, enabled: bool, cx: &mut Context<Self>) {
        let Some(controller) = self.remote.controller.clone() else {
            return;
        };
        if !self.remote.saving.insert(id.clone()) {
            return;
        }
        let work = cx.background_executor().spawn({
            let controller = controller.clone();
            let id = id.clone();
            async move { controller.automatic(&id, enabled).await }
        });
        cx.spawn(async move |view, cx| {
            let result = work.await;
            let _ = view.update(cx, |s, cx| {
                if s.remote.controller.as_ref() != Some(&controller) {
                    return;
                }
                s.remote.saving.remove(&id);
                if let Some(device) = s.remote.devices.iter_mut().find(|d| d.id == id) {
                    device.info = controller.info(&id);
                    if let Err(message) = result {
                        s.message(message, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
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
        if !self.checked("phoneRemote") {
            return card.child(self.hint(
                "Enable Phone remote above to install or pair a Samsung TV on this network.",
            ));
        }
        if self.remote.address.is_none() {
            return card.child(self.hint(if self.remote.loopback {
                "This build listens only on this PC. Enable home-network access to pair a TV."
            } else {
                "Connect the PC to a private home network and wait for the phone remote to start listening to pair a TV."
            }));
        }
        card.when(self.remote.controller.is_some(), |card| {
            card.child(self.hint("Install BlackPearl on a TV at home using your Samsung signing profile."))
                .child(row().mt(px(8.)).mb(px(12.)).child(self.primary_button(
                    "add-samsung-tv", "Add Samsung TV", true, cx, |s, w, cx| {
                        s.open_tv_setup(None, w, cx);
                        Ok(())
                    }
                )))
        })
        .child(self.hint(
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
            return paired.child(self.hint(if self.remote.controller.is_some() && self.remote.address.is_some() {
                "No devices paired yet. Choose Pair a phone or Add Samsung TV to get started."
            } else {
                "No phones or TVs yet. Choose Pair a phone and scan the code with BlackPearl Mobile."
            }));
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
                if let Some(version) = &device.info.version {
                    entry = entry.child(self.hint(format!("TV app {version}")));
                }
                let copy = device.id.clone();
                let id = device.id.clone();
                let mut actions = row()
                    .mt(px(8.))
                    .gap(px(8.))
                    .flex_wrap()
                    .child(self.button(
                        ("copy-tv", index),
                        "Copy TV update ID",
                        true,
                        cx,
                        move |_, _, cx| {
                            cx.write_to_clipboard(gpui::ClipboardItem::new_string(copy.clone()));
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
                    ));
                if self.remote.controller.is_some() && self.remote.address.is_some() {
                    let id = device.id.clone();
                    let enabled = !self.remote.saving.contains(&id);
                    actions = actions.child(self.button(
                        ("manage-tv", index),
                        "Manage TV",
                        enabled,
                        cx,
                        move |s, w, cx| {
                            s.open_tv_setup(Some(id.clone()), w, cx);
                            Ok(())
                        },
                    ));
                    if let Some(version) = &device.info.available
                        && device.info.local
                        && !device.info.automatic
                    {
                        let id = device.id.clone();
                        let version = version.clone();
                        actions = actions.child(self.primary_button(
                            ("install-tv", index),
                            format!("Install {version}"),
                            enabled,
                            cx,
                            move |s, _, _| {
                                if let Some(controller) = &s.remote.controller {
                                    controller.install(&id, &version);
                                }
                                Ok(())
                            },
                        ));
                    }
                }
                if device.info.local {
                    let id = device.id.clone();
                    entry = entry
                        .child(
                            self.switch(
                                ("automatic-tv", index),
                                "Install TV updates automatically",
                                device.info.automatic,
                                !self.remote.saving.contains(&id),
                                cx,
                                move |s, enabled, cx| {
                                    s.tv_automatic(id.clone(), enabled, cx);
                                    Ok(())
                                },
                            )
                            .mt(px(8.)),
                        )
                        .child(self.hint(
                            "Updates wait for the TV library to be open and idle for 90 seconds.",
                        ));
                }
                entry = entry.child(actions).when_some(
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
