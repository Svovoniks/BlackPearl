//! The dialog owns one signing session. Phone status changes can update the
//! pairing without rebuilding the fields or losing the selected certificates.
use super::*;
use crate::phone::TvSetup;
use gpui::FocusHandle;
use std::net::Ipv4Addr;

const INSTRUCTIONS: &str = "https://developer.samsung.com/smarttv/develop/getting-started/setting-up-sdk/creating-certificates.html";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Step {
    Start,
    Import,
    Confirm,
    Backup,
    Pair,
    Paired,
}

#[derive(Clone, Copy)]
enum FileChoice {
    Author,
    Distributor,
    Folder,
}

impl FileChoice {
    fn prompt(self) -> &'static str {
        match self {
            Self::Author => "Choose author file",
            Self::Distributor => "Choose distributor file",
            Self::Folder => "Save an encrypted TV profile backup",
        }
    }
}

#[derive(Clone, Copy)]
enum Action {
    Go(Step),
    Find,
    Connect,
    Found(usize),
    CopyId,
    Pick(FileChoice),
    Check,
    Install,
    Pair,
    Save,
}

pub(in crate::settings) struct Wizard {
    controller: TvController,
    session: TvSetup,
    paired: Option<String>,
    pc: String,
    step: Step,
    status: String,
    pending: Option<Task<()>>,
    scroll: ScrollHandle,
    trigger: Option<FocusHandle>,
    focus: FocusHandle,
    close: FocusHandle,
    address: Entity<TextInput>,
    found: Vec<String>,
    target: String,
    device_id: String,
    expires: String,
    author: Option<PathBuf>,
    distributor: Option<PathBuf>,
    password: Entity<TextInput>,
    confirmation: Entity<TextInput>,
    code: Entity<TextInput>,
    submitting_code: bool,
}

impl Drop for Wizard {
    fn drop(&mut self) {
        self.session.cancel();
    }
}

impl Settings {
    pub(super) fn open_tv_setup(
        &mut self,
        paired: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (Some(controller), Some(pc)) =
            (self.remote.controller.clone(), self.remote.address.clone())
        else {
            return;
        };
        let mut field = |placeholder: &'static str, masked: bool, limit: Option<usize>| {
            let input = cx.new(|cx| {
                let mut input = TextInput::new(placeholder, self.theme, cx);
                input.set_masked(masked, cx);
                input
            });
            cx.subscribe_in(
                &input,
                window,
                move |s, input, event: &InputEvent, w, cx| {
                    let Some(dialog) = &mut s.remote.wizard else {
                        return;
                    };
                    match event {
                        InputEvent::Escape => s.close_tv_setup(w, cx),
                        _ if dialog.pending.is_some() => return,
                        InputEvent::Changed(value) => {
                            if let Some(max) = limit
                                && value.chars().count() > max
                            {
                                input.update(cx, |i, cx| {
                                    i.set_value(value.chars().take(max).collect::<String>(), cx)
                                });
                            }
                            dialog.status.clear();
                        }
                        InputEvent::Submit => {
                            let action = match dialog.step {
                                Step::Start => Action::Connect,
                                Step::Import => Action::Check,
                                Step::Backup => Action::Pick(FileChoice::Folder),
                                Step::Pair => Action::Pair,
                                _ => return,
                            };
                            dialog.act(action, w, cx);
                        }
                    }
                    cx.notify();
                },
            )
            .detach();
            input
        };
        let address = field("TV address", false, Some(15));
        let password = field("", true, None);
        let confirmation = field("", true, None);
        let code = field("TV pairing code", false, Some(48));
        let trigger = window.focused(cx);
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        self.remote.wizard = Some(Wizard {
            session: controller.setup(paired.clone()),
            controller,
            pc,
            paired,
            step: Step::Start,
            status: String::new(),
            pending: None,
            scroll: ScrollHandle::new(),
            trigger,
            focus,
            close: cx.focus_handle().tab_stop(true),
            address,
            found: Vec::new(),
            target: String::new(),
            device_id: String::new(),
            expires: String::new(),
            author: None,
            distributor: None,
            password,
            confirmation,
            code,
            submitting_code: false,
        });
        self.clear_tv_code(cx);
        cx.notify();
    }

    fn close_tv_setup(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(wizard) = self.remote.wizard.take()
            && let Some(trigger) = &wizard.trigger
        {
            trigger.focus(window, cx);
        }
        cx.notify();
    }
}

fn certificate(path: &Path) -> bool {
    path.extension()
        .and_then(|s| s.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("p12") || ext.eq_ignore_ascii_case("pfx"))
}

fn valid_backup(password: &str, confirmation: &str) -> bool {
    // Match the Windows signing helper's String.Length.
    password.encode_utf16().count() >= 12 && password == confirmation
}

fn import_command(author: &Path, distributor: &Path, first: &str, second: &str) -> Value {
    json!({
        "op":"import", "authorPath":author, "distributorPath":distributor,
        "authorPassword":first, "distributorPassword":if second.is_empty() {first} else {second}
    })
}

impl Wizard {
    fn clear_passwords(&self, cx: &mut Context<Settings>) {
        for field in [&self.password, &self.confirmation] {
            field.update(cx, |i, cx| i.set_value("", cx));
        }
    }

    fn go(&mut self, step: Step, cx: &mut Context<Settings>) {
        self.step = step;
        self.status.clear();
        self.scroll.set_offset(point(px(0.), px(0.)));
        self.clear_passwords(cx);
        self.submitting_code = false;
        self.code.update(cx, |i, cx| i.set_value("", cx));
        self.author = None;
        self.distributor = None;
    }

    pub(super) fn refresh(&mut self, pc: Option<&str>, cx: &mut Context<Settings>) {
        self.pc = pc.unwrap_or_default().into();
        // Mobile pairing also arrives here. A different device pairing during
        // this step must never be offered the profile for the installed TV.
        if self.step == Step::Pair
            && let Some(id) = self.controller.paired_at(&self.target)
        {
            self.paired = Some(id);
            self.go(Step::Paired, cx);
        }
    }

    pub(super) fn pair_message(&mut self, message: &str) {
        // Only report the response to our code submission. Other TVs can
        // pair at the same time and send their own success notifications.
        if self.submitting_code {
            self.submitting_code = false;
            self.status = message.into();
        }
    }

    fn act(&mut self, action: Action, window: &mut Window, cx: &mut Context<Settings>) {
        if self.pending.is_some() {
            return;
        }
        if self.pc.is_empty()
            && matches!(
                action,
                Action::Find | Action::Connect | Action::Found(_) | Action::Pair
            )
        {
            self.status = "Reconnect this PC to your home network to continue.".into();
            return;
        }
        let (message, command) = match action {
            Action::Go(step) => {
                self.focus.focus(window, cx);
                self.go(step, cx);
                return;
            }
            Action::Find => {
                self.found.clear();
                let pc = self.pc.split(':').next().unwrap_or_default();
                ("Looking for Samsung TVs…", json!({"op":"find","pc":pc}))
            }
            Action::Connect | Action::Found(_) => {
                let address = if let Some(id) = &self.paired {
                    let Some(address) = self.controller.info(id).address else {
                        self.status =
                            "Open this paired TV’s app on your home network first.".into();
                        return;
                    };
                    address
                } else if let Action::Found(index) = action {
                    let Some(address) = self.found.get(index).cloned() else {
                        return;
                    };
                    self.address
                        .update(cx, |i, cx| i.set_value(address.clone(), cx));
                    address
                } else {
                    self.address.read(cx).value().trim().to_owned()
                };
                if !address.parse::<Ipv4Addr>().is_ok_and(|ip| ip.is_private()) {
                    self.status = "Enter the TV’s private IPv4 address from Network Status.".into();
                    return;
                }
                self.target = address;
                (
                    "Reading the TV’s Samsung device ID…",
                    json!({"op":"identify","address":self.target}),
                )
            }
            Action::CopyId => {
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(self.device_id.clone()));
                self.status = "Samsung device ID copied.".into();
                return;
            }
            Action::Pick(choice) => {
                self.pick(choice, window, cx);
                return;
            }
            Action::Check => {
                let (Some(author), Some(distributor)) = (&self.author, &self.distributor) else {
                    self.status = "Choose both certificate files.".into();
                    return;
                };
                let command = import_command(
                    author,
                    distributor,
                    self.password.read(cx).value(),
                    self.confirmation.read(cx).value(),
                );
                self.clear_passwords(cx);
                ("Checking the signing profile…", command)
            }
            Action::Install => (
                "Verifying, signing and installing…",
                json!({"op":"install"}),
            ),
            Action::Pair => {
                let code = self.code.read(cx).value().to_owned();
                self.code.update(cx, |i, cx| i.set_value("", cx));
                self.submitting_code = true;
                cx.emit(SettingsEvent::EnrollTv(code));
                return;
            }
            Action::Save => {
                let Some(id) = &self.paired else { return };
                (
                    "Saving the profile…",
                    json!({"op":"save", "id":id, "address":self.target}),
                )
            }
        };
        self.request(message, command, window, cx);
    }

    fn pick(&mut self, choice: FileChoice, window: &mut Window, cx: &mut Context<Settings>) {
        let folder = matches!(choice, FileChoice::Folder);
        if folder
            && !valid_backup(
                self.password.read(cx).value(),
                self.confirmation.read(cx).value(),
            )
        {
            self.status = "Enter matching passwords of at least 12 characters.".into();
            return;
        }
        let answer = cx.prompt_for_paths(PathPromptOptions {
            files: !folder,
            directories: folder,
            multiple: false,
            prompt: Some(choice.prompt().into()),
        });
        self.status.clear();
        self.focus.focus(window, cx);
        self.pending = Some(cx.spawn_in(window, async move |view, cx| {
            let answer = answer.await;
            let _ = view.update_in(cx, |s, window, cx| {
                let Some(dialog) = &mut s.remote.wizard else { return };
                dialog.pending = None;
                cx.notify();
                let path = match answer {
                    Ok(Ok(None)) => return,
                    Ok(Ok(Some(mut paths))) if paths.len() == 1 => paths.remove(0),
                    _ => {
                        dialog.status = "Could not open the chooser. Try again.".into();
                        return;
                    }
                };
                if path.to_str().is_none() {
                    dialog.status = "Choose a path with a valid Unicode name.".into();
                    return;
                }
                if !folder && !certificate(&path) {
                    dialog.status = "Choose a .p12 or .pfx certificate file.".into();
                    return;
                }
                match choice {
                    FileChoice::Author => dialog.author = Some(path),
                    FileChoice::Distributor => dialog.distributor = Some(path),
                    FileChoice::Folder => {
                        let command = json!({"op":"backup", "folder":path, "password":dialog.password.read(cx).value()});
                        dialog.clear_passwords(cx);
                        dialog.request("Saving encrypted backup…", command, window, cx);
                    }
                }
            });
        }));
    }

    fn request(
        &mut self,
        message: &str,
        command: Value,
        window: &mut Window,
        cx: &mut Context<Settings>,
    ) {
        let op = command["op"].as_str().unwrap().to_owned();
        let session = self.session.clone();
        self.status = message.into();
        self.focus.focus(window, cx);
        self.pending = Some(cx.spawn_in(window, async move |view, cx| {
            let response = session.request(command).await;
            let _ = view.update_in(cx, |s, w, cx| {
                let Some(dialog) = &mut s.remote.wizard else {
                    return;
                };
                dialog.pending = None;
                cx.notify();
                let result = match response {
                    Ok(value) => value,
                    Err(message) => {
                        dialog.status = message;
                        return;
                    }
                };
                match op.as_str() {
                    "find" => {
                        dialog.found =
                            serde_json::from_value(result["addresses"].clone()).unwrap_or_default();
                        dialog.status = if dialog.found.is_empty() {
                            "No TV replied. Enter its address manually."
                        } else {
                            "Choose your TV’s address."
                        }
                        .into();
                    }
                    "identify" | "import" => {
                        if op == "identify" {
                            let Some(id) = result["deviceId"].as_str().filter(|s| !s.is_empty())
                            else {
                                dialog.status = "Could not read the Samsung device ID.".into();
                                return;
                            };
                            dialog.device_id = id.into();
                        }
                        if let Some(expires) = result["expires"].as_str().filter(|s| !s.is_empty())
                        {
                            dialog.expires = expires.into();
                            dialog.go(Step::Confirm, cx);
                        } else if op == "identify" {
                            dialog.go(Step::Import, cx);
                            dialog.status = result["note"].as_str().unwrap_or_default().into();
                        } else {
                            dialog.status =
                                "Could not verify the certificate expiration date.".into();
                        }
                    }
                    "backup" => {
                        dialog.go(Step::Confirm, cx);
                        dialog.status = "Backup saved in a new BlackPearl-TV folder.".into();
                    }
                    "install" => {
                        dialog.go(Step::Pair, cx);
                        dialog.refresh(s.remote.address.as_deref(), cx);
                    }
                    "save" => {
                        if let Some(device) = s
                            .remote
                            .devices
                            .iter_mut()
                            .find(|d| Some(&d.id) == dialog.paired.as_ref())
                        {
                            device.info = dialog.controller.info(&device.id);
                        }
                        s.close_tv_setup(w, cx);
                        cx.emit(SettingsEvent::Status("TV signing profile saved.".into()));
                    }
                    _ => unreachable!(),
                }
            });
        }));
    }
}

impl Wizard {
    fn page(&self, s: &Settings, cx: &Context<Settings>) -> Div {
        let ready = self.pending.is_none();
        let button = |id: ElementId, text: SharedString, primary: bool, action: Action| {
            let run = move |s: &mut Settings, w: &mut Window, cx: &mut Context<Settings>| {
                if let Some(dialog) = &mut s.remote.wizard {
                    dialog.act(action, w, cx);
                }
                Ok(())
            };
            if primary {
                s.primary_button(id, text, ready, cx, run)
            } else {
                s.button(id, text, ready, cx, run)
            }
        };
        let primary =
            |label: &'static str, action| button(label.into(), label.into(), true, action);
        let secondary =
            |label: &'static str, action| button(label.into(), label.into(), false, action);
        let actions = || row().flex_wrap().gap(px(8.)).mt(px(4.));
        let field = |label: &'static str, input: &Entity<TextInput>| {
            col()
                .gap(px(5.))
                .child(label_text(label))
                .child(input.clone())
        };
        let value = |text: &str| {
            let label = if text.is_empty() {
                "Waiting for a home network address…"
            } else {
                text
            };
            label_text(label.to_owned())
                .bg(s.theme.well)
                .rounded(px(10.))
                .px(px(12.))
                .py(px(9.))
        };
        let page = |heading: &'static str, note: &'static str| {
            col()
                .gap(px(10.))
                .p(px(4.))
                .child(
                    title(heading)
                        .text_size(px(19.))
                        .line_height(px(26.))
                        .mb(px(0.)),
                )
                .child(s.hint(note))
        };
        match self.step {
            Step::Start if self.paired.is_some() => page("Manage Samsung TV",
                "Open BlackPearl on this TV. The PC will confirm its device ID before setting up local updates.")
                .child(actions().child(primary("Connect to TV", Action::Connect))),
            Step::Start => {
                let pc = self.pc.split(':').next().unwrap_or_default();
                let mut found = actions();
                for (index, address) in self.found.iter().enumerate() {
                    found = found.child(button(("tv-found", index).into(), address.clone().into(), false, Action::Found(index)));
                }
                page("1   Connect your TV",
                    "Connect the TV and this PC to the same home network. Open Apps → App Settings on the TV and enter 12345. Menus vary by TV.")
                    .child(label_text("Turn on Developer Mode and enter this Host PC IP"))
                    .child(value(pc))
                    .child(s.hint("Restart the TV, then find it here or enter its IPv4 address from Network Status."))
                    .child(field("TV address", &self.address))
                    .when(!self.found.is_empty(), |d| d.child(found))
                    .child(actions().child(primary("Find my TV", Action::Find))
                        .child(secondary("Connect", Action::Connect)))
            }
            Step::Import => {
                let file = |choice: FileChoice, path: Option<&Path>| {
                    row().gap(px(10.)).flex_wrap()
                        .child(secondary(choice.prompt(), Action::Pick(choice)))
                        .when_some(path.and_then(Path::file_name), |row, name| {
                            row.child(s.hint(name.to_string_lossy().into_owned()).flex_1().min_w(px(90.)))
                        })
                };
                page("2   Import Samsung certificates",
                    "For a new profile, use Samsung Certificate Manager on your development computer. Sign in there and add this TV’s device ID. Reuse your original author certificate for updates.")
                    .child(label_text("Samsung device ID"))
                    .child(value(&self.device_id))
                    .child(row().flex_wrap().gap(px(12.))
                        .child(secondary("Copy device ID", Action::CopyId))
                        .child(s.link("Samsung instructions ↗", INSTRUCTIONS, cx)))
                    .child(s.hint("Choose your .p12 or .pfx files and enter their certificate passwords. Never enter your Samsung account password here."))
                    .child(file(FileChoice::Author, self.author.as_deref()))
                    .child(field("Author certificate password", &self.password))
                    .child(file(FileChoice::Distributor, self.distributor.as_deref()))
                    .child(field("Distributor password, if different", &self.confirmation))
                    .child(actions().child(primary("Check certificates", Action::Check))
                        .child(secondary("Back", Action::Go(Step::Start))))
            }
            Step::Confirm => {
                let (heading, note, submit) = if self.paired.is_some() {
                    ("Use local signing",
                        "Local signing replaces any previous update method for this pairing. Automatic updates stay off unless already enabled for local signing.",
                        primary("Save profile", Action::Save))
                } else {
                    ("3   Install BlackPearl",
                        "BlackPearl will verify the GitHub release, sign it here and install it on your TV. Use Manage TV for an existing pairing.",
                        primary("Install on TV", Action::Install))
                };
                page(heading, note)
                    .child(value(&format!("Samsung TV at {}   ·   Certificates valid until {}", self.target, self.expires)))
                    .child(s.hint("Your Windows account will protect the keys on this PC. Keep an encrypted backup of the original author certificate."))
                    .child(actions().child(submit)
                        .child(secondary("Import another profile", Action::Go(Step::Import)))
                        .child(secondary("Back up keys", Action::Go(Step::Backup)))
                        .child(secondary("Back", Action::Go(Step::Start))))
            }
            Step::Backup => page("Back up your signing keys",
                "Choose a new password for the two encrypted .p12 files. Store the backup and password safely.")
                .child(field("Backup password, at least 12 characters", &self.password))
                .child(field("Confirm password", &self.confirmation))
                .child(actions().child(primary("Choose folder", Action::Pick(FileChoice::Folder)))
                    .child(secondary("Back", Action::Go(Step::Confirm)))),
            Step::Pair => page("4   Pair your TV",
                "The installer reported success. Open BlackPearl on the TV. Enter the address below and choose Show pairing code.")
                .child(label_text("PC address for playback"))
                .child(value(&self.pc))
                .child(field("TV pairing code", &self.code))
                .child(s.hint("You can also scan the code in BlackPearl Mobile under Play on → Pair a TV."))
                .child(actions().child(primary("Pair TV", Action::Pair))),
            Step::Paired => page("TV paired",
                "Save the signing profile to check for TV updates from this PC. You can turn on automatic updates later under Paired phones and TVs.")
                .child(actions().child(primary("Save for updates", Action::Save))),
        }
    }

    pub(in crate::settings) fn overlay(
        &self,
        s: &Settings,
        window: &mut Window,
        cx: &mut Context<Settings>,
    ) -> Div {
        let t = s.theme;
        let busy = self.pending.is_some();
        if !self.focus.contains_focused(window, cx) {
            self.focus.focus(window, cx);
        }
        let body = div()
            .relative()
            .flex_1()
            .min_h_0()
            .child(
                div()
                    .id("tv-setup-page")
                    .size_full()
                    .pr(px(14.))
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .child(self.page(s, cx)),
            )
            .child(crate::scrollbar::vertical(
                "tv-setup-scroll",
                &self.scroll,
                t,
            ))
            .when(busy, |body| {
                body.child(
                    div()
                        .absolute()
                        .inset_0()
                        .occlude()
                        .bg(t.surface.opacity(0.45)),
                )
            });
        let footer = row()
            .flex_none()
            .mt(px(14.))
            .gap(px(12.))
            .child(
                s.hint(self.status.clone())
                    .text_color(t.accent)
                    .flex_1()
                    .min_w_0(),
            )
            .child(
                s.button("tv-setup-close", "Close", true, cx, |s, w, cx| {
                    s.close_tv_setup(w, cx);
                    Ok(())
                })
                .track_focus(&self.close),
            );
        let dialog = div()
            .flex()
            .flex_col()
            .w(px(552.))
            .max_w_full()
            .h(px(600.))
            .max_h_full()
            .rounded(px(20.))
            .p(px(18.))
            .bg(t.surface)
            .border_1()
            .border_color(t.line)
            .shadow_lg()
            .child(body)
            .child(footer);
        div()
            .absolute()
            .inset_0()
            .occlude()
            .flex()
            .items_center()
            .justify_center()
            .bg(gpui::rgba(0x00000088))
            .track_focus(&self.focus)
            .tab_group()
            .tab_stop(false)
            .on_key_down(cx.listener(|s, ev: &KeyDownEvent, w, cx| {
                let Some(dialog) = &s.remote.wizard else {
                    return;
                };
                match ev.keystroke.key.as_str() {
                    "escape" => s.close_tv_setup(w, cx),
                    "tab" => {
                        if dialog.pending.is_some() {
                            dialog.close.focus(w, cx);
                        } else if ev.keystroke.modifiers.shift {
                            w.focus_prev(cx);
                            if !dialog.focus.contains_focused(w, cx) {
                                dialog.close.focus(w, cx);
                            }
                        } else {
                            w.focus_next(cx);
                            if !dialog.focus.contains_focused(w, cx) {
                                dialog.focus.focus(w, cx);
                                w.focus_next(cx);
                            }
                        }
                    }
                    "pageup" | "pagedown" => {
                        let dy = dialog.scroll.bounds().size.height;
                        let y = dialog.scroll.offset().y;
                        let next = if ev.keystroke.key == "pageup" {
                            y + dy
                        } else {
                            y - dy
                        };
                        dialog.scroll.set_offset(point(
                            px(0.),
                            next.clamp(-dialog.scroll.max_offset().y, px(0.)),
                        ));
                        cx.notify();
                    }
                    _ => return,
                }
                cx.stop_propagation();
            }))
            .child(dialog)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn certificate_files_and_passwords_match_the_import_dialog() {
        let author = Path::new("author.P12");
        let distributor = Path::new("distributor.pFx");
        assert!(certificate(author) && certificate(distributor));
        assert!(!certificate(Path::new("author.p12.txt")));
        assert!(!certificate(Path::new("certificate")));
        let command = import_command(author, distributor, " first ", "");
        assert_eq!(
            command,
            json!({
                "op":"import", "authorPath":"author.P12", "distributorPath":"distributor.pFx",
                "authorPassword":" first ", "distributorPassword":" first "
            })
        );
        let separate = import_command(author, distributor, "one", "two");
        assert_eq!(separate["distributorPassword"], "two");
    }

    #[test]
    fn backup_requires_the_exact_same_password_and_windows_minimum_length() {
        assert!(!valid_backup("12345678901", "12345678901"));
        assert!(!valid_backup("123456789012", "123456789012 "));
        assert!(valid_backup("123456789012", "123456789012"));
        assert!(valid_backup("1234567890🔑", "1234567890🔑"));
    }
}
