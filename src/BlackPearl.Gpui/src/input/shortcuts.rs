//! Editing commands are scoped to focused text fields. On KDE, read the same
//! standard shortcut overrides as KConfig without requiring Qt in the player.
use super::*;
use gpui::{Action, KeyBinding, KeyBindingContextPredicate, KeyBindingMetaIndex};
use std::{collections::HashMap, path::Path, rc::Rc};

#[cfg(target_os = "linux")]
mod kde;

// An explicit empty list disables an action. Higher layers win collisions,
// including those with a different action's built-in shortcut.
type Overrides = HashMap<String, (usize, Vec<String>)>;

pub fn bind_keys(profile: &Path, cx: &mut App) {
    #[cfg(target_os = "linux")]
    kde::initialize(profile, cx);
    #[cfg(not(target_os = "linux"))]
    {
        let _ = profile;
        apply(&Overrides::new(), false, cx);
    }
}

fn bindings(overrides: &Overrides, kde: bool) -> Vec<(usize, String, &'static dyn Action)> {
    let mut keys = Vec::new();
    let mut add = |name: &str,
                   defaults: &[&str],
                   action: &'static dyn Action,
                   select: Option<&'static dyn Action>| {
        let mut bind = |layer, key: &str| {
            keys.push((layer, key.to_owned(), action));
            if let Some(select) = select
                && !key.contains(' ')
                && !key.contains("shift-")
            {
                keys.push((layer, format!("shift-{key}"), select));
            }
        };
        if let Some((layer, assigned)) = overrides.get(name) {
            for key in assigned {
                bind(*layer, key);
            }
        } else {
            for key in defaults {
                bind(0, key);
            }
        }
    };

    add("", &["backspace"], &Backspace, None);
    add("", &["delete"], &Delete, None);
    add("", &["left"], &Left, Some(&SelectLeft));
    add("", &["right"], &Right, Some(&SelectRight));
    add("", &["enter"], &Submit, None);
    add("", &["escape"], &Escape, None);
    add("", &["ctrl-k"], &DeleteToEnd, None);
    // Qt's single-line editor has a separate DeleteCompleteLine command.
    // KDE's optional Clear action can supply another shortcut.
    if kde {
        add(
            "Paste Selection",
            &["ctrl-shift-insert"],
            &PasteSelection,
            None,
        );
        add("", &["ctrl-u"], &ClearLine, None);
    } else {
        add("", &["ctrl-u"], &DeleteToStart, None);
    }
    add("Clear", &[], &ClearLine, None);
    add("SelectAll", &["ctrl-a"], &SelectAll, None);
    add("Deselect", &["ctrl-shift-a"], &Deselect, None);
    add("Paste", &["ctrl-v", "shift-insert"], &Paste, None);
    add("Copy", &["ctrl-c", "ctrl-insert"], &Copy, None);
    add("Cut", &["ctrl-x", "shift-delete"], &Cut, None);
    add("Undo", &["ctrl-z"], &Undo, None);
    add("Redo", &["ctrl-shift-z", "ctrl-y"], &Redo, None);
    add("BeginningOfLine", &["home"], &Home, Some(&SelectHome));
    add("EndOfLine", &["end"], &End, Some(&SelectEnd));
    add("Begin", &["ctrl-home"], &Home, Some(&SelectHome));
    add("End", &["ctrl-end"], &End, Some(&SelectEnd));
    add(
        "BackwardWord",
        &["ctrl-left"],
        &WordLeft,
        Some(&SelectWordLeft),
    );
    add(
        "ForwardWord",
        &["ctrl-right"],
        &WordRight,
        Some(&SelectWordRight),
    );
    add("DeleteWordBack", &["ctrl-backspace"], &DeleteWordLeft, None);
    add(
        "DeleteWordForward",
        &["ctrl-delete"],
        &DeleteWordRight,
        None,
    );

    // GPUI resolves ties in reverse registration order.
    keys.sort_by_key(|(layer, _, _)| *layer);
    keys
}

fn apply(overrides: &Overrides, kde: bool, cx: &mut App) {
    const TEXT: KeyBindingMetaIndex = KeyBindingMetaIndex(1);
    let context = Rc::new(KeyBindingContextPredicate::parse("TextInput").unwrap());
    // Keep unrelated bindings and discard any previous text shortcuts.
    let mut keys: Vec<_> = cx
        .key_bindings()
        .borrow()
        .bindings()
        .filter(|binding| binding.meta() != Some(TEXT))
        .cloned()
        .collect();
    for (_, key, action) in bindings(overrides, kde) {
        if let Ok(binding) = KeyBinding::load(
            &key,
            action.boxed_clone(),
            Some(context.clone()),
            false,
            None,
            cx,
        ) {
            keys.push(binding.with_meta(TEXT));
        }
    }
    cx.clear_key_bindings();
    cx.bind_keys(keys);
}
