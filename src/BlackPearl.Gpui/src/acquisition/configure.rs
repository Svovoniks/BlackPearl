//! Settings and the acquisition picker share the same schema editor. Preserve
//! unlisted fields and existing JSON types, including custom choice values.
use super::*;
use serde::Deserialize;
use serde_json::Value;
use std::fs;
use view::{col, row};

#[derive(Deserialize)]
pub(crate) struct Field {
    key: String,
    pub(crate) label: String,
    #[serde(default, rename = "type")]
    pub(crate) kind: String,
    pub(crate) choices: Option<Vec<String>>,
    default: Option<Value>,
    pub(crate) help: Option<String>,
}
pub(crate) struct Config {
    pub title: String,
    path: PathBuf,
    pub(crate) fields: Vec<(Field, Entity<TextInput>)>,
    error: String,
}

fn read(path: &std::path::Path) -> Result<Value> {
    plugin::check_unlinked(path.parent().context("No plugin folder.")?)?;
    plugin::check_unlinked(path)?;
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

impl Field {
    fn initial(&mut self, options: &Value) -> String {
        let value = self
            .key
            .split('.')
            .try_fold(options, |node, key| node.get(key))
            .filter(|v| !v.is_null())
            .or(self.default.as_ref())
            .map(as_text)
            .unwrap_or_default();
        if self.kind == "choice" {
            let choices = self.choices.get_or_insert_default();
            if !value.is_empty() && !choices.contains(&value) {
                choices.push(value.clone());
            }
        }
        value
    }

    fn apply(&self, root: &mut Value, text: &str) -> Result<()> {
        // As in WPF, passwords and selected choice strings are literal.
        let text = match self.kind.as_str() {
            "choice" | "password" => text,
            _ => text.trim(),
        };
        let mut parts = self.key.split('.').peekable();
        let mut node = root;
        while let Some(key) = parts.next() {
            anyhow::ensure!(!key.is_empty(), "A setting is missing its key.");
            let object = node
                .as_object_mut()
                .context("Expected a settings object.")?;
            if parts.peek().is_some() {
                node = object.entry(key).or_insert_with(|| serde_json::json!({}));
                if node.is_null() {
                    *node = serde_json::json!({});
                }
                continue;
            }
            if text.is_empty() {
                object.remove(key);
            } else if !object.get(key).is_some_and(|v| as_text(v) == text) {
                let value = if self.kind == "number" {
                    Value::from(
                        text.parse::<i32>()
                            .with_context(|| format!("Enter a whole number for {}.", self.label))?,
                    )
                } else {
                    Value::from(text)
                };
                object.insert(key.to_owned(), value);
            }
            break;
        }
        Ok(())
    }
}

fn schema(path: &std::path::Path) -> Result<Vec<Field>> {
    plugin::check_unlinked(path)?;
    let data = fs::read_to_string(path)?;
    let fields: Vec<plugin::wire::Object<Field>> =
        serde_json::from_str(data.trim_start_matches('\u{feff}'))?;
    anyhow::ensure!(!fields.is_empty(), "The plugin defines no settings.");
    Ok(fields.into_iter().map(|field| field.0).collect())
}

fn save_fields<'a>(
    path: &std::path::Path,
    values: impl Iterator<Item = (&'a Field, &'a str)>,
) -> Result<()> {
    let mut root = read(path)?;
    for (spec, text) in values {
        spec.apply(&mut root, text)?;
    }
    let mut file = tempfile::NamedTempFile::new_in(path.parent().context("No plugin folder.")?)?;
    serde_json::to_writer_pretty(&mut file, &root)?;
    file.persist(path)?;
    Ok(())
}

impl Config {
    fn new(plugin: &Plugin, t: Theme, cx: &mut Context<Acquisition>) -> Result<Self> {
        Self::open(
            &plugin.name,
            plugin.dir.join("settings.json"),
            plugin.schema.as_deref().context("No settings schema.")?,
            t,
            cx,
        )
    }

    pub(crate) fn open(
        name: &str,
        path: PathBuf,
        file: &std::path::Path,
        t: Theme,
        cx: &mut App,
    ) -> Result<Self> {
        let v = read(&path)?;
        let mut fields = Vec::new();
        for mut spec in schema(file)? {
            let value = spec.initial(&v);
            let input = cx.new(|cx| {
                let mut i = TextInput::new("", t, cx);
                i.set_masked(spec.kind == "password", cx);
                i.set_value(value, cx);
                i
            });
            fields.push((spec, input));
        }
        Ok(Self {
            title: format!("{name} settings"),
            path,
            fields,
            error: String::new(),
        })
    }
    pub(crate) fn save(&self, cx: &App) -> Result<()> {
        save_fields(
            &self.path,
            self.fields
                .iter()
                .map(|(spec, input)| (spec, input.read(cx).value())),
        )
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

#[cfg(test)]
mod tests {
    use super::{Field, Result, fs, read, save_fields, schema};
    use serde_json::json;

    #[test]
    fn schema_changes_preserve_other_fields() -> Result<()> {
        let mut data = json!({"one":{"two":2},"extra":true});
        let mut field: Field =
            serde_json::from_value(json!({"key":"one.three","label":"Three","type":"number"}))?;
        field.apply(&mut data, "3")?;
        assert_eq!(data, json!({"one":{"two":2,"three":3},"extra":true}));
        field.key = "extra.child".into();
        assert!(field.apply(&mut data, "4").is_err());
        Ok(())
    }

    #[test]
    fn both_plugin_editors_keep_custom_choices_types_and_credentials() -> Result<()> {
        let root = tempfile::tempdir()?;
        let file = root.path().join("schema.json");
        let path = root.path().join("settings.json");
        fs::write(
            &file,
            "\u{feff}".to_string()
                + r#"[
            {"key":"downloader","type":"choice","label":"Download with","choices":["magnet","qbittorrent"]},
            {"Key":"baseUrl","LABEL":"Mirror","Type":"text"},
            {"key":"resolution","label":"Quality","type":"number","default":"1080"},
            {"key":"login.password","label":"Password","type":"password"},
            {"key":"login.username","label":"Username"}
        ]"#,
        )?;
        let existing = json!({"downloader":"aria2","baseUrl":5,"login":{"password":"  literal "},"custom":true,"titles":{"A":{"id":1}}});
        fs::write(&path, format!("\u{feff}{existing}"))?;
        let data = read(&path)?;
        let mut fields = schema(&file)?;
        let values = fields
            .iter_mut()
            .map(|f| f.initial(&data))
            .collect::<Vec<_>>();
        assert_eq!(
            fields[0].choices.as_ref().unwrap(),
            &["magnet", "qbittorrent", "aria2"]
        );
        let save = |values: &[String]| {
            save_fields(&path, fields.iter().zip(values.iter().map(String::as_str)))
        };
        save(&values)?;
        let mut expected = existing;
        expected["resolution"] = json!(1080);
        assert_eq!(read(&path)?, expected);
        let mut changed = values;
        changed[0] = "magnet".into();
        changed[2] = "not numeric".into();
        assert!(save(&changed).is_err());
        assert_eq!(read(&path)?, expected);
        changed[2].clear();
        changed[3].clear();
        save(&changed)?;
        expected["downloader"] = json!("magnet");
        expected.as_object_mut().unwrap().remove("resolution");
        expected["login"] = json!({});
        assert_eq!(read(&path)?, expected);
        Ok(())
    }
}
