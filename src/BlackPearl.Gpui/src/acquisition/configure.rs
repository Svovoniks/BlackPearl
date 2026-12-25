//! The picker's provider settings use the installed plugin's schema. Preserve
//! unlisted fields and existing JSON types, including custom choice values.
use super::*;
use serde::Deserialize;
use serde_json::Value;
use std::fs;
use view::{col, row};

#[derive(Deserialize)]
struct Field {
    key: String,
    label: String,
    #[serde(default, rename = "type")]
    kind: String,
    choices: Option<Vec<String>>,
    default: Option<Value>,
    help: Option<String>,
}
pub(super) struct Config {
    pub title: String,
    path: PathBuf,
    fields: Vec<(Field, Entity<TextInput>)>,
    error: String,
}

fn read(path: &std::path::Path) -> Result<Value> {
    anyhow::ensure!(!path.is_symlink(), "Can't edit a linked settings file.");
    if !path.try_exists()? {
        return Ok(serde_json::json!({}));
    }
    let data = fs::read_to_string(path)?;
    let v: Value = serde_json::from_str(data.trim_start_matches('\u{feff}'))?;
    anyhow::ensure!(v.is_object(), "Plugin settings must be an object.");
    Ok(v)
}
fn as_text(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        _ => value.to_string(),
    }
}

impl Config {
    fn new(plugin: &Plugin, t: Theme, cx: &mut Context<Acquisition>) -> Result<Self> {
        let schema = fs::read_to_string(plugin.schema.as_ref().context("No settings schema.")?)?;
        let specs: Vec<Field> = serde_json::from_str(schema.trim_start_matches('\u{feff}'))?;
        let path = plugin.dir.join("settings.json");
        let v = read(&path)?;
        let mut fields = Vec::new();
        for mut spec in specs {
            let original = spec.key.split('.').try_fold(&v, |node, k| node.get(k));
            let value = original
                .filter(|o| !o.is_null())
                .or(spec.default.as_ref())
                .map(as_text)
                .unwrap_or_default();
            if spec.kind == "choice" {
                let choices = spec.choices.get_or_insert_default();
                if !value.is_empty() && !choices.contains(&value) {
                    choices.push(value.clone())
                }
            }
            let input = cx.new(|cx| {
                let mut i = TextInput::new("", t, cx);
                i.set_masked(spec.kind == "password", cx);
                i.set_value(value, cx);
                i
            });
            fields.push((spec, input));
        }
        Ok(Self {
            title: format!("{} settings", plugin.name),
            path,
            fields,
            error: String::new(),
        })
    }
    fn save(&self, cx: &App) -> Result<()> {
        let mut root = read(&self.path)?;
        for (spec, input) in &self.fields {
            let text = input.read(cx).value();
            let text = if spec.kind == "password" {
                text
            } else {
                text.trim()
            };
            let mut parts = spec.key.split('.').peekable();
            let mut node = &mut root;
            while let Some(k) = parts.next() {
                anyhow::ensure!(!k.is_empty(), "A setting is missing its key.");
                if !node.is_object() {
                    *node = serde_json::json!({});
                }
                let object = node.as_object_mut().unwrap();
                if parts.peek().is_some() {
                    node = object.entry(k).or_insert(Value::Null);
                    continue;
                }
                if text.is_empty() {
                    object.remove(k);
                } else if !object.get(k).is_some_and(|x| as_text(x) == text) {
                    let value = if spec.kind == "number" {
                        Value::from(
                            text.parse::<i32>()
                                .context("Enter a whole number for numeric settings.")?,
                        )
                    } else {
                        Value::from(text)
                    };
                    object.insert(k.into(), value);
                }
                break;
            }
        }
        let mut file =
            tempfile::NamedTempFile::new_in(self.path.parent().context("No plugin folder.")?)?;
        serde_json::to_writer_pretty(&mut file, &root)?;
        file.persist(&self.path)?;
        Ok(())
    }
}

impl Acquisition {
    pub(super) fn configure(&mut self, cx: &mut Context<Self>) {
        let Some(p) = &mut self.picker else { return };
        p.menu = None;
        match Config::new(p.plugin(), self.theme, cx) {
            Ok(config) => self.config = Some(config),
            Err(e) => {
                self.dialog = Some(Dialog::Error(format!(
                    "Couldn't load provider settings. {e}"
                )))
            }
        }
        cx.notify();
    }
    pub(super) fn configure_view(&self, config: &Config, cx: &Context<Self>) -> Div {
        let t = self.theme;
        let mut body = col()
            .id("provider-fields")
            .flex_1()
            .gap(px(12.))
            .overflow_y_scroll();
        for (i, (field, input)) in config.fields.iter().enumerate() {
            let mut panel = col().flex_none().gap(px(6.)).child(field.label.clone());
            if field.kind == "choice" {
                let mut choices = row().gap(px(5.)).flex_wrap();
                for (j, text) in field.choices.iter().flatten().enumerate() {
                    let selected = input.read(cx).value() == text;
                    let update = input.clone();
                    let value = text.clone();
                    choices = choices.child(
                        view::control(
                            (SharedString::from(format!("setting-{i}")), j),
                            t,
                            true,
                            selected,
                        )
                        .child(text.clone())
                        .on_click(cx.listener(move |_, _, _, cx| {
                            update.update(cx, |x, cx| x.set_value(value.clone(), cx));
                            cx.notify();
                        })),
                    );
                }
                panel = panel.child(choices)
            } else {
                panel = panel.child(input.clone())
            }
            body = body.child(panel.when_some(field.help.clone(), |d, h| d.child(self.muted(h))));
        }
        col()
            .flex_1()
            .gap(px(12.))
            .child(body)
            .when(!config.error.is_empty(), |d| {
                d.child(div().text_color(t.danger).child(config.error.clone()))
            })
            .child(
                row()
                    .justify_end()
                    .flex_none()
                    .gap(px(8.))
                    .child(
                        self.button("cancel-provider", "Cancel", false, true, cx, |s, _, cx| {
                            s.config = None;
                            cx.notify()
                        }),
                    )
                    .child(self.button(
                        "save-provider",
                        "Save settings",
                        true,
                        true,
                        cx,
                        |s, _, cx| {
                            if let Some(config) = &mut s.config {
                                match config.save(cx) {
                                    Ok(()) => {
                                        s.config = None;
                                        if let Some(p) = &s.picker {
                                            s.select_provider(p.index, cx)
                                        }
                                    }
                                    Err(e) => config.error = e.to_string(),
                                }
                            }
                            cx.notify()
                        },
                    )),
            )
    }
}
