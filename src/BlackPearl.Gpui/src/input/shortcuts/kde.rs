use super::{Overrides, apply};
use gpui::App;
use notify::{Config, Event, EventKindMask, RecommendedWatcher, RecursiveMode, Watcher};
use std::{
    env, fs,
    path::{Path, PathBuf},
    time::Duration,
};

pub(super) fn initialize(profile: &Path, cx: &mut App) {
    let desktop = env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
    let kde = desktop.split(':').any(|d| d.eq_ignore_ascii_case("KDE"))
        || (desktop.is_empty() && env::var_os("KDE_FULL_SESSION").is_some());
    let mut files = vec![profile.join("shortcuts.conf")];
    if kde {
        let dirs = env::var_os("XDG_CONFIG_DIRS")
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| "/etc/xdg".into());
        let mut system: Vec<_> = env::split_paths(&dirs)
            .filter(|p| p.is_absolute())
            .collect();
        system.reverse();
        let user = env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .or_else(|| env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")));
        files.extend(system.into_iter().chain(user).map(|p| p.join("kdeglobals")));
    }
    let mut current = read(&files);
    apply(&current, kde, cx);

    // Watch parent directories because KConfig saves by atomic replacement.
    let (send, receive) = async_channel::bounded(1);
    let watched = files.clone();
    let config = Config::default().with_event_kinds(
        EventKindMask::CREATE
            | EventKindMask::REMOVE
            | EventKindMask::MODIFY_NAME
            | EventKindMask::MODIFY_DATA,
    );
    let Ok(mut watcher) = RecommendedWatcher::new(
        move |event: notify::Result<Event>| {
            if let Ok(event) = event
                && event.paths.iter().any(|path| watched.contains(path))
            {
                let _ = send.try_send(());
            }
        },
        config,
    ) else {
        return;
    };
    for directory in files.iter().filter_map(|file| file.parent()) {
        let _ = watcher.watch(directory, RecursiveMode::NonRecursive);
    }
    cx.spawn(async move |cx| {
        let _watcher = watcher;
        while receive.recv().await.is_ok() {
            cx.background_executor()
                .timer(Duration::from_millis(75))
                .await;
            let paths = files.clone();
            let next = cx
                .background_executor()
                .spawn(async move { read(&paths) })
                .await;
            if next != current {
                cx.update(|cx| apply(&next, kde, cx));
                current = next;
            }
        }
    })
    .detach();
}

fn read(files: &[PathBuf]) -> Overrides {
    let mut overrides = Overrides::new();
    for (index, path) in files.iter().enumerate() {
        if let Ok(contents) = fs::read_to_string(path) {
            merge(&mut overrides, index + 1, &contents);
        }
    }
    overrides
}

fn merge(overrides: &mut Overrides, layer: usize, contents: &str) {
    let mut shortcuts = false;
    for line in contents.lines().map(str::trim) {
        if line.starts_with('[') {
            shortcuts = line == "[Shortcuts]";
        } else if shortcuts
            && !line.starts_with('#')
            && let Some((name, value)) = line.split_once('=')
            && !name.trim().is_empty()
        {
            // QKeySequence::listToString separates alternatives with "; "
            // and strokes of one sequence with ", ". Both can be keys too.
            let keys = value.trim().split("; ").filter_map(sequence).collect();
            overrides.insert(name.trim().to_owned(), (layer, keys));
        }
    }
}

fn sequence(value: &str) -> Option<String> {
    let mut strokes = Vec::new();
    for stroke in value.split(", ") {
        let lower = stroke.trim().to_ascii_lowercase();
        let mut key = lower.as_str();
        let mut result = String::new();
        while key != "+"
            && let Some((modifier, rest)) = key.split_once('+')
        {
            result.push_str(match modifier {
                "meta" => "super-",
                "ctrl" => "ctrl-",
                "alt" => "alt-",
                "shift" => "shift-",
                _ => return None,
            });
            key = rest;
        }
        if strokes.len() >= 4
            || key.is_empty()
            || key == "none"
            || key.contains(char::is_whitespace)
        {
            return None;
        }
        // Never intercept ordinary typing as the start of a shortcut.
        if strokes.is_empty()
            && (result.is_empty() || result == "shift-")
            && (key.chars().count() == 1 || key == "space")
        {
            return None;
        }
        result.push_str(match key {
            "del" => "delete",
            "ins" => "insert",
            "esc" => "escape",
            "return" => "enter",
            "pgup" => "pageup",
            "pgdown" => "pagedown",
            "\\\\" => "\\",
            _ => key,
        });
        strokes.push(result);
    }
    Some(strokes.join(" "))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::{
        ClearLine, DeleteToStart, DeleteWordLeft, SelectWordLeft, Undo, shortcuts::bindings,
    };

    fn matches<T: 'static>(overrides: &Overrides, kde: bool, key: &str) -> bool {
        bindings(overrides, kde)
            .into_iter()
            .rev()
            .find(|(_, k, _)| k == key)
            .is_some_and(|(_, _, action)| action.as_any().is::<T>())
    }

    #[test]
    fn unassigned_clear_has_no_implicit_alt_shortcut() {
        let mut prefs = Overrides::new();
        assert!(!matches::<ClearLine>(&prefs, true, "alt-backspace"));
        assert!(matches::<ClearLine>(&prefs, true, "ctrl-u"));
        assert!(matches::<DeleteToStart>(&prefs, false, "ctrl-u"));
        merge(&mut prefs, 1, "[Shortcuts]\nClear=Alt+Backspace");
        assert!(matches::<ClearLine>(&prefs, true, "alt-backspace"));
        merge(&mut prefs, 2, "[Shortcuts]\nUndo=Alt+Backspace");
        assert!(matches::<Undo>(&prefs, true, "alt-backspace"));
        assert!(!matches::<Undo>(&prefs, true, "ctrl-z"));
        merge(&mut prefs, 3, "[Shortcuts]\nClear=Alt+Del\nUndo=");
        assert!(matches::<ClearLine>(&prefs, true, "alt-delete"));
        assert!(!matches::<ClearLine>(&prefs, true, "alt-backspace"));
        merge(&mut prefs, 4, "[Shortcuts]\nClear=none");
        assert!(!matches::<ClearLine>(&prefs, true, "alt-delete"));
    }

    #[test]
    fn alternate_bindings_replace_defaults_and_shift_extends_movement() {
        let mut prefs = Overrides::new();
        merge(
            &mut prefs,
            1,
            "[Shortcuts]\nDeleteWordBack=Ctrl+T; Alt+D\nBackwardWord=Meta+Left\n[Other]\nDeleteWordBack=Ctrl+B",
        );
        assert!(matches::<DeleteWordLeft>(&prefs, true, "ctrl-t"));
        assert!(matches::<DeleteWordLeft>(&prefs, true, "alt-d"));
        assert!(!matches::<DeleteWordLeft>(&prefs, true, "ctrl-backspace"));
        assert!(matches::<SelectWordLeft>(&prefs, true, "shift-super-left"));
        assert!(!matches::<SelectWordLeft>(&prefs, true, "shift-ctrl-left"));
    }

    #[test]
    fn reads_qt_sequences_without_capturing_ordinary_text() {
        let mut prefs = Overrides::new();
        merge(
            &mut prefs,
            1,
            "[Shortcuts]\nCopy=Meta+C; Ctrl+K, Ctrl+C; Ctrl+Ins\nCut=",
        );
        assert_eq!(prefs["Copy"].1, ["super-c", "ctrl-k ctrl-c", "ctrl-insert"]);
        assert!(prefs["Cut"].1.is_empty());
        assert_eq!(sequence("Ctrl++").as_deref(), Some("ctrl-+"));
        assert_eq!(sequence("Alt+;").as_deref(), Some("alt-;"));
        for invalid in [
            "",
            "none",
            "X",
            "Shift+A",
            "Space",
            "Ctrl+",
            "Unknown+Del",
            "Ctrl+A, Q, W, E, R",
        ] {
            assert_eq!(sequence(invalid), None);
        }
    }
}
