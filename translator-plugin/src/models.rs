use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    env, fs, io,
    path::{Path, PathBuf},
    thread::{self, JoinHandle},
};

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Model(String);

pub fn label(model: Option<&Model>) -> &str {
    model.map(Model::id).unwrap_or("Codex 默认")
}

impl Model {
    pub fn parse(id: &str) -> Option<Self> {
        // Only accept model IDs. In particular, never accept CLI flags or Win32 menu formatting.
        (id.len() <= 128
            && id.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
            && id
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"-_.:/".contains(&c)))
        .then(|| Self(id.to_owned()))
    }

    pub fn id(&self) -> &str {
        &self.0
    }
}

// Only single-pass reasoning levels. Ultra delegates work and Persistent is
// a long-running mode. This translator always runs one --no-subagents request.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Effort(&'static str, &'static str);

impl Effort {
    const LEVELS: [Self; 7] = [
        Self("none", "None"),
        Self("minimal", "Minimal"),
        Self("low", "Light"),
        Self("medium", "Medium"),
        Self("high", "High"),
        Self("xhigh", "Extra High"),
        Self("max", "Max"),
    ];

    pub fn parse(id: &str) -> Option<Self> {
        Self::LEVELS.into_iter().find(|level| level.0 == id)
    }

    pub fn id(self) -> &'static str {
        self.0
    }

    pub fn name(self) -> &'static str {
        self.1
    }
}

#[derive(Clone, Debug, Default)]
pub struct EffortOptions {
    supported: Vec<Effort>,
    default: Option<Effort>,
}

impl EffortOptions {
    pub fn from_entry(entry: &Value) -> Self {
        let levels = entry["supported_reasoning_levels"].as_array();
        let supported: Vec<_> = Effort::LEVELS
            .into_iter()
            .filter(|level| {
                levels.is_some_and(|items| items.iter().any(|item| item["effort"] == level.id()))
            })
            .collect();
        let default = entry["default_reasoning_level"]
            .as_str()
            .and_then(Effort::parse)
            .filter(|level| supported.contains(level));
        Self { supported, default }
    }

    pub fn available(&self) -> bool {
        !self.supported.is_empty()
    }

    pub fn choices(&self) -> Vec<Option<Effort>> {
        // None means no CLI override, even when the catalog lists a default.
        std::iter::once(None)
            .chain(self.supported.iter().copied().map(Some))
            .collect()
    }

    pub fn label(&self, selected: Option<Effort>) -> String {
        match (selected, self.default) {
            (Some(level), _) => level.name().into(),
            (None, Some(level)) => format!("模型默认（{}）", level.name()),
            (None, None) => "模型默认".into(),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Settings {
    pub model: Option<Model>,
    efforts: BTreeMap<String, Effort>,
}

// '$' is not a valid model ID, so the automatic model has its own preference.
const AUTO: &str = "$default";

impl Settings {
    fn key(&self) -> &str {
        self.model.as_ref().map(Model::id).unwrap_or(AUTO)
    }

    pub fn effort(&self, options: &EffortOptions) -> Option<Effort> {
        self.efforts
            .get(self.key())
            .copied()
            .filter(|level| options.supported.contains(level))
    }

    pub fn set_effort(&mut self, choice: Option<Effort>) {
        let key = self.key().to_owned();
        if let Some(level) = choice {
            self.efforts.insert(key, level);
        } else {
            self.efforts.remove(&key);
        }
    }

    pub fn load() -> Self {
        settings_path()
            .ok()
            .and_then(|path| read_settings(&path))
            .unwrap_or_default()
    }

    pub fn save(&self) -> io::Result<()> {
        write_settings(&settings_path()?, self)
    }
}

fn settings_path() -> io::Result<PathBuf> {
    env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join("BeauTranslator").join("settings.json"))
        .ok_or_else(|| io::Error::other("LOCALAPPDATA unavailable"))
}

fn read_settings(path: &Path) -> Option<Settings> {
    let settings: Value = serde_json::from_slice(&fs::read(path).ok()?).ok()?;
    let model = settings.get("model")?.as_str().and_then(Model::parse);
    let mut efforts = BTreeMap::new();
    if let Some(saved) = settings["reasoning_efforts"].as_object() {
        for (key, value) in saved {
            if (key == AUTO || Model::parse(key).is_some())
                && let Some(level) = value.as_str().and_then(Effort::parse)
            {
                efforts.insert(key.clone(), level);
            }
        }
    }
    Some(Settings { model, efforts })
}

fn write_settings(path: &Path, settings: &Settings) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    // A failed save must leave the previous preference intact.
    let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
    let efforts: BTreeMap<_, _> = settings
        .efforts
        .iter()
        .map(|(key, level)| (key, level.id()))
        .collect();
    let data = json!({
        "model": settings.model.as_ref().map(Model::id),
        "reasoning_efforts": efforts,
    });
    fs::write(&tmp, data.to_string())?;
    if let Err(error) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(tmp);
        return Err(error);
    }
    Ok(())
}

struct Entry {
    model: Model,
    options: EffortOptions,
}

fn parse_catalog(data: &[u8]) -> Vec<Entry> {
    let Ok(value) = serde_json::from_slice::<Value>(data) else {
        return vec![];
    };
    let Some(entries) = value.get("models").and_then(Value::as_array) else {
        return vec![];
    };
    let mut ranked = Vec::new();
    for entry in entries {
        if entry["visibility"] != "list" {
            continue;
        }
        if let Some(inputs) = entry["input_modalities"].as_array()
            && !inputs.iter().any(|mode| mode == "text")
        {
            continue;
        }
        if let Some(model) = entry["slug"].as_str().and_then(Model::parse) {
            let priority = entry["priority"].as_u64().unwrap_or(u64::MAX);
            ranked.push((
                priority,
                Entry {
                    model,
                    options: EffortOptions::from_entry(entry),
                },
            ));
        }
    }
    ranked.sort_by_key(|(priority, _)| *priority);
    let mut models: Vec<Entry> = Vec::new();
    for (_, entry) in ranked {
        if !models.iter().any(|item| item.model == entry.model) {
            models.push(entry);
        }
    }
    models
}

fn cached_models() -> Vec<Entry> {
    let home = env::var_os("CODEX_HOME")
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
        .or_else(|| env::home_dir().map(|dir| dir.join(".codex")));
    home.and_then(|dir| fs::read(dir.join("models_cache.json")).ok())
        .map(|bytes| parse_catalog(&bytes))
        .unwrap_or_default()
}

pub struct Catalog {
    models: Vec<Entry>,
    bundled: Option<JoinHandle<Vec<Entry>>>,
}

impl Catalog {
    pub fn new() -> Self {
        let models = cached_models();
        // A fresh CLI installation may not have an account catalog yet. Do not block the tray.
        let bundled = models.is_empty().then(|| {
            thread::spawn(|| {
                crate::codex::bundled_models()
                    .map(|bytes| parse_catalog(&bytes))
                    .unwrap_or_default()
            })
        });
        Self { models, bundled }
    }

    pub fn refresh(&mut self) {
        let refreshed = cached_models();
        if !refreshed.is_empty() {
            self.models = refreshed;
            self.bundled = None;
        }
    }

    pub fn options(&mut self, current: Option<&Model>) -> EffortOptions {
        if let Some(handle) = self.bundled.take_if(|h| h.is_finished()) {
            self.models = handle.join().unwrap_or_default();
        }
        if let Some(model) = current {
            return self
                .models
                .iter()
                .find(|entry| &entry.model == model)
                .map(|entry| entry.options.clone())
                .unwrap_or_default();
        }
        // With no --model the CLI can select a different model after an update.
        // Offer only the levels common to the visible models.
        let Some(first) = self.models.first() else {
            return EffortOptions::default();
        };
        let mut supported = first.options.supported.clone();
        supported.retain(|level| {
            self.models
                .iter()
                .all(|entry| entry.options.supported.contains(level))
        });
        EffortOptions {
            supported,
            default: None,
        }
    }

    pub fn choices(&self, current: Option<&Model>) -> Vec<Option<Model>> {
        let mut choices = vec![None]; // Codex default, with no --model argument.
        if let Some(selected) = current
            && !self.models.iter().any(|entry| &entry.model == selected)
        {
            choices.push(Some(selected.clone()));
        }
        choices.extend(self.models.iter().map(|entry| Some(entry.model.clone())));
        choices
    }

    pub fn loading(&self) -> bool {
        self.bundled.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_lists_visible_text_models_once_in_priority_order() {
        let data = br#"{"models":[
            {"visibility":"list","slug":"b","priority":3},
            {"visibility":"hide","slug":"secret","priority":1},
            {"visibility":"list","slug":"a","priority":2,"input_modalities":["text","image"]},
            {"visibility":"list","slug":"b"},
            {"visibility":"list","slug":"image","input_modalities":["image"]},
            {"visibility":"list","slug":"--unexpected-option"}
        ]}"#;
        assert_eq!(
            parse_catalog(data)
                .iter()
                .map(|item| item.model.id())
                .collect::<Vec<_>>(),
            ["a", "b"]
        );
        assert!(parse_catalog(b"broken").is_empty());
    }

    #[test]
    fn model_options_filter_unknown_levels_and_intersect_for_automatic_model() {
        let data = br#"{"models":[
            {"visibility":"list","slug":"one","default_reasoning_level":"low",
             "supported_reasoning_levels":[{"effort":"max"},{"effort":"xhigh"},{"effort":"high"},
                {"effort":"high"},{"effort":"medium"},{"effort":"low"},{"effort":"ultra"},
                {"effort":"persistent"},{"effort":"--help"},{"effort":"x&y"}]},
            {"visibility":"list","slug":"two","default_reasoning_level":"unknown",
             "supported_reasoning_levels":[{"effort":"medium"},{"effort":"high"}]},
            {"visibility":"hide","slug":"hidden","supported_reasoning_levels":[]}
        ]}"#;
        let mut catalog = Catalog {
            models: parse_catalog(data),
            bundled: None,
        };
        let one = catalog.options(Model::parse("one").as_ref());
        assert_eq!(one.label(None), "模型默认（Light）");
        assert_eq!(one.choices()[0], None);
        assert_eq!(
            one.supported.iter().map(|e| e.name()).collect::<Vec<_>>(),
            ["Light", "Medium", "High", "Extra High", "Max"]
        );
        let automatic = catalog.options(None);
        assert_eq!(
            automatic.choices(),
            [None, Effort::parse("medium"), Effort::parse("high")]
        );
        assert_eq!(automatic.label(None), "模型默认");
        assert!(
            !catalog
                .options(Model::parse("missing").as_ref())
                .available()
        );
        assert_eq!(catalog.options(Model::parse("two").as_ref()).default, None);
        assert_eq!(EffortOptions::from_entry(&Value::Null).choices(), [None]);
    }

    #[test]
    fn model_and_auto_preferences_survive_upgrade_switch_reset_and_reload() {
        let dir = env::temp_dir().join(format!("beau-translator-test-{}", std::process::id()));
        let path = dir.join("settings.json");
        fs::create_dir(&dir).unwrap();
        assert_eq!(read_settings(&path), None);
        let options = EffortOptions::from_entry(&json!({
            "supported_reasoning_levels":[{"effort":"max"},{"effort":"high"},{"effort":"medium"}]
        }));
        fs::write(&path, r#"{"model":"gpt-6.2-sol"}"#).unwrap();
        let mut saved = read_settings(&path).unwrap();
        assert_eq!(saved.model, Model::parse("gpt-6.2-sol"));
        assert_eq!(saved.effort(&options), None);
        saved.set_effort(Effort::parse("high"));
        saved.model = Model::parse("second.model-1");
        assert_eq!(saved.effort(&options), None);
        saved.set_effort(Effort::parse("max"));
        saved.model = None;
        saved.set_effort(Effort::parse("medium"));
        write_settings(&path, &saved).unwrap();
        let mut loaded = read_settings(&path).unwrap();
        assert_eq!(loaded, saved);
        assert_eq!(loaded.effort(&options), Effort::parse("medium"));
        loaded.model = Model::parse("gpt-6.2-sol");
        assert_eq!(loaded.effort(&options), Effort::parse("high"));
        loaded.set_effort(None);
        write_settings(&path, &loaded).unwrap();
        let mut reset = read_settings(&path).unwrap();
        assert_eq!(reset.effort(&options), None);
        reset.model = Model::parse("second.model-1");
        assert_eq!(reset.effort(&EffortOptions::default()), None);
        assert_eq!(reset.effort(&options), Effort::parse("max"));
        fs::write(
            &path,
            r#"{"model":"a","reasoning_efforts":{"a":"--help","--bad":"high","b":123}}"#,
        )
        .unwrap();
        let invalid = read_settings(&path).unwrap();
        assert_eq!(invalid.model, Model::parse("a"));
        assert!(invalid.efforts.is_empty());
        for invalid in [r#"{"model":"--help"}"#, r#"{"model":"a&b"}"#, "{"] {
            fs::write(&path, invalid).unwrap();
            assert_eq!(
                read_settings(&path).unwrap_or_default(),
                Settings::default()
            );
        }
        fs::remove_file(path).unwrap();
        fs::remove_dir(dir).unwrap();
    }
}
