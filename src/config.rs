//! Settings from `~/.config/llm-code/config.toml`.

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::io;
use std::path::Path;
use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

const DEFAULT_CONTEXT: usize = 8192;
/// Small models make more mistakes in code and tool calls above this.
pub const MAX_TEMPERATURE: f64 = 0.2;

/// A length of time as Ollama reads it, such as 30m or 1h30m.
static DURATION: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^-?(\d+(\.\d+)?(ms|s|m|h))+$").unwrap());

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub model: Option<String>,
    pub ollama_url: String,
    /// Seconds before a command is stopped.
    pub command_timeout: u64,
    /// Whether the model answers after a command the user ran with `!`.
    pub respond_to_bash_commands: bool,
    // The same settings as `ModelConfig`, for all models. Serde cannot reject
    // unknown names together with `flatten`, so they are repeated here.
    context: Option<usize>,
    think: Option<Think>,
    keep_alive: Option<KeepAlive>,
    options: ModelOptions,
    /// Settings for single models, by name.
    models: BTreeMap<String, ModelConfig>,
    /// From the command line or the chat. These win over the file.
    #[serde(skip)]
    pub chosen: ModelConfig,
}

/// What can be set for a model. Anything left out is up to the next level: the
/// general settings, and then the model itself.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ModelConfig {
    /// Context window in tokens.
    pub context: Option<usize>,
    pub think: Option<Think>,
    pub keep_alive: Option<KeepAlive>,
    pub options: ModelOptions,
}

/// On, off, or a level the model defines.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(untagged)]
pub enum Think {
    Switch(bool),
    Level(String),
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(untagged)]
pub enum KeepAlive {
    Seconds(i64),
    Duration(String),
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(untagged)]
pub enum Stop {
    One(String),
    Many(Vec<String>),
}

/// Ollama's options for how a model picks its words.
#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct ModelOptions {
    #[serde(skip_serializing_if = "Option::is_none")]
    temperature: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    top_k: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    top_p: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    min_p: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    repeat_penalty: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    repeat_last_n: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    seed: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    stop: Option<Stop>,
    // Known to Ollama but managed by the app. Listed to explain that.
    #[serde(skip_serializing)]
    num_ctx: Option<toml::Value>,
    #[serde(skip_serializing)]
    num_predict: Option<toml::Value>,
}

/// The settings to use for one model.
#[derive(Debug, Clone, PartialEq)]
pub struct Settings {
    pub context: usize,
    pub think: Option<Think>,
    pub keep_alive: Option<KeepAlive>,
    /// Only what was set; the rest is up to the model.
    pub options: Map<String, Value>,
}

impl Default for Settings {
    fn default() -> Self {
        Self { context: DEFAULT_CONTEXT, think: None, keep_alive: None, options: Map::new() }
    }
}

impl Settings {
    /// Lowers a model's `own` temperature if it is too high for coding. One that
    /// the user set stays as it is. Ollama uses 0.8 for models without one.
    pub fn limit_temperature(&mut self, own: Option<f64>) {
        if !self.options.contains_key("temperature") && own.is_none_or(|t| t > MAX_TEMPERATURE) {
            self.options.insert("temperature".into(), json!(MAX_TEMPERATURE));
        }
    }
}

impl Think {
    /// Reads what a user typed.
    pub fn parse(text: &str) -> Self {
        match text.trim().to_lowercase().as_str() {
            "on" | "true" | "yes" => Self::Switch(true),
            "off" | "false" | "no" => Self::Switch(false),
            _ => Self::Level(text.trim().into()),
        }
    }

    /// Why a model that accepts `values` cannot use this setting. Ollama itself
    /// ignores levels it does not know. No values means the model does not say.
    pub fn problem(&self, values: &[Value]) -> Option<String> {
        if values.is_empty() || values.contains(&json!(self)) {
            return None;
        }
        let known: Vec<_> = values.iter().filter_map(|v| serde_json::from_value::<Self>(v.clone()).ok()).collect();
        let known = known.iter().map(Self::to_string).collect::<Vec<_>>().join(", ");
        Some(format!("This model does not have the thinking setting \"{self}\". It has: {known}."))
    }
}

impl fmt::Display for Think {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(match self {
            Self::Switch(true) => "on",
            Self::Switch(false) => "off",
            Self::Level(level) => level,
        })
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            model: None,
            ollama_url: "http://localhost:11434".into(),
            command_timeout: 120,
            respond_to_bash_commands: true,
            context: None,
            think: None,
            keep_alive: None,
            options: ModelOptions::default(),
            models: BTreeMap::new(),
            chosen: ModelConfig::default(),
        }
    }
}

impl Config {
    pub fn load(path: &Path) -> Result<Self, String> {
        match fs::read_to_string(path) {
            Ok(text) => toml::from_str(&text).map_err(|e| format!("Problem in {}:\n{e}", path.display())),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(format!("Could not read {}: {e}", path.display())),
        }
    }

    fn general(&self) -> ModelConfig {
        ModelConfig {
            context: self.context,
            think: self.think.clone(),
            keep_alive: self.keep_alive.clone(),
            options: self.options.clone(),
        }
    }

    pub fn check(&self) -> Result<(), String> {
        if self.command_timeout == 0 {
            return Err("The command timeout must be at least 1 second.".into());
        }
        self.chosen.check()?;
        self.general().check()?;
        for (name, model) in &self.models {
            model.check().map_err(|e| format!("In the settings for {name}: {e}"))?;
        }
        Ok(())
    }

    /// The levels that apply to `model`, later ones winning.
    fn levels(&self, model: &str) -> [(ModelConfig, &'static str); 3] {
        let full = |name: &str| if name.contains(':') { name.to_string() } else { format!("{name}:latest") };
        let own = self.models.iter().find(|(name, _)| full(name) == full(model)).map(|(_, m)| m.clone());
        [
            (self.general(), "general settings"),
            (own.unwrap_or_default(), "settings for this model"),
            (self.chosen.clone(), "chosen for this run"),
        ]
    }

    /// What to use for `model`: first what was chosen for this run, then its own
    /// section, then the general settings.
    pub fn settings(&self, model: &str) -> Settings {
        let mut settings = Settings::default();
        for (level, _) in self.levels(model) {
            settings.context = level.context.unwrap_or(settings.context);
            settings.think = level.think.or(settings.think);
            settings.keep_alive = level.keep_alive.or(settings.keep_alive);
            if let Value::Object(options) = json!(level.options) {
                settings.options.extend(options);
            }
        }
        settings
    }

    /// Where a setting for `model` comes from. None if the user did not set it.
    pub fn source(&self, model: &str, is_set: impl Fn(&ModelConfig) -> bool) -> Option<&'static str> {
        self.levels(model).into_iter().rev().find(|(level, _)| is_set(level)).map(|(_, source)| source)
    }
}

impl ModelConfig {
    pub fn sets_option(&self, name: &str) -> bool {
        json!(self.options).get(name).is_some()
    }

    fn check(&self) -> Result<(), String> {
        let o = &self.options;
        if self.context.is_some_and(|c| c < 2048) {
            return Err("The context size must be at least 2048 tokens.".into());
        }
        if o.num_ctx.is_some() {
            return Err("Use context instead of num_ctx, outside of options.".into());
        }
        if o.num_predict.is_some() {
            return Err("num_predict cannot be set. The reply gets all the room left in the context.".into());
        }
        if o.temperature.is_some_and(|t| t < 0.0) {
            return Err("temperature must not be negative.".into());
        }
        for (name, value) in [("top_p", o.top_p), ("min_p", o.min_p)] {
            if value.is_some_and(|v| !(0.0..=1.0).contains(&v)) {
                return Err(format!("{name} must be between 0 and 1."));
            }
        }
        if let Some(KeepAlive::Duration(d)) = &self.keep_alive
            && !DURATION.is_match(d)
        {
            return Err(format!("keep_alive \"{d}\" is not a time. Use one such as \"30m\", or -1 for always."));
        }
        Ok(())
    }
}

/// The line that sets the model, up to its value, and what follows the value.
static MODEL_LINE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"^(\s*model\s*=\s*)(?:"(?:[^"\\]|\\.)*"|'[^']*')(.*)$"#).unwrap());

/// Makes `model` the default, keeping the rest of the file as it is.
pub fn save_model(path: &Path, model: &str) -> io::Result<()> {
    let old = match fs::read_to_string(path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        old => old.unwrap_or_default(),
    };
    let value = toml::Value::from(model).to_string();
    let mut found = false;
    let mut top = true;
    let mut lines = Vec::new();
    for line in old.split('\n') {
        // Settings below the first [section] belong to that section.
        top &= !line.trim_start().starts_with('[');
        match MODEL_LINE.captures(line) {
            Some(c) if top && !found => {
                found = true;
                lines.push(format!("{}{value}{}", &c[1], &c[2]));
            }
            _ => lines.push(line.to_string()),
        }
    }
    let new = if found { lines.join("\n") } else { format!("model = {value}\n{old}") };
    // Never leave a file behind that says something else, or cannot be read.
    let want = toml::from_str::<Config>(&old).map(|c| Config { model: Some(model.into()), ..c });
    if want.is_err() || toml::from_str(&new) != want {
        return Err(io::Error::other(format!("please change the model in {} yourself", path.display())));
    }
    if let Some(folder) = path.parent() {
        fs::create_dir_all(folder)?;
    }
    fs::write(path, new)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loads_and_saves() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a/config.toml");
        assert_eq!(Config::load(&path).unwrap(), Config::default());
        fs::create_dir(dir.path().join("a")).unwrap();
        fs::write(&path, "# mine\ncontext = 4096\n").unwrap();
        save_model(&path, "x\"y:1b").unwrap();
        let c = Config::load(&path).unwrap();
        assert_eq!((c.model.as_deref(), c.settings("any").context), (Some("x\"y:1b"), 4096));
        assert!(fs::read_to_string(&path).unwrap().contains("# mine"));
        fs::write(&path, "contxt = 1").unwrap();
        assert!(Config::load(&path).unwrap_err().contains("contxt"));
    }

    #[test]
    fn saving_a_model_changes_only_that_line() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let save = |old: &str| {
            fs::write(&path, old).unwrap();
            let result = save_model(&path, "b:2");
            (result.is_ok(), fs::read_to_string(&path).unwrap())
        };
        let section = "[models.\"a:1\"]\nthink = false\n";
        let (ok, new) = save(&format!("# top\nmodel = \"a:1\"  # mine\ncontext = 4096\n{section}"));
        assert!(ok);
        assert_eq!(new, format!("# top\nmodel = \"b:2\"  # mine\ncontext = 4096\n{section}"));
        assert_eq!(save(section), (true, format!("model = \"b:2\"\n{section}")));
        // Unusual but valid, or broken: left alone.
        for old in ["\"model\" = \"a:1\"\n", "contxt = 1\n"] {
            assert_eq!(save(old), (false, old.to_string()));
        }
    }

    const FULL: &str = r#"
context = 4096
think = false
keep_alive = "30m"
[options]
temperature = 0
top_k = 10
[models."big:1b"]
context = 16384
think = "high"
keep_alive = -1
[models."big:1b".options]
temperature = 0.5
stop = ["END"]
[models.plain]
think = true
"#;

    #[test]
    fn the_nearest_setting_wins() {
        assert_eq!(Config::default().settings("x"), Settings::default());
        let mut c: Config = toml::from_str(FULL).unwrap();
        c.check().unwrap();
        let s = c.settings("other:1b");
        assert_eq!((s.context, s.think, json!(s.keep_alive)), (4096, Some(Think::Switch(false)), json!("30m")));
        assert_eq!(json!(s.options), json!({"temperature": 0.0, "top_k": 10}));
        let s = c.settings("big:1b");
        assert_eq!((s.context, s.think, json!(s.keep_alive)), (16384, Some(Think::Level("high".into())), json!(-1)));
        assert_eq!(json!(s.options), json!({"temperature": 0.5, "top_k": 10, "stop": ["END"]}));
        assert_eq!(c.settings("plain:latest").think, Some(Think::Switch(true)));
        c.chosen = ModelConfig { context: Some(2048), think: Some(Think::parse("off")), ..Default::default() };
        let s = c.settings("big:1b");
        assert_eq!((s.context, s.think), (2048, Some(Think::Switch(false))));
    }

    #[test]
    fn a_high_temperature_must_be_chosen_by_the_user() {
        let limited = |set: Option<f64>, own: Option<f64>| {
            let mut s = Settings::default();
            s.options.extend(set.map(|t| ("temperature".to_string(), json!(t))));
            s.limit_temperature(own);
            s.options.get("temperature").and_then(Value::as_f64)
        };
        assert_eq!(limited(None, Some(0.9)), Some(0.2));
        assert_eq!(limited(None, None), Some(0.2));
        assert_eq!(limited(None, Some(0.1)), None);
        assert_eq!(limited(Some(1.0), Some(0.1)), Some(1.0));
    }

    #[test]
    fn explains_wrong_settings() {
        let problem = |text: &str| match toml::from_str::<Config>(text) {
            Ok(c) => c.check().unwrap_err(),
            Err(e) => e.to_string(),
        };
        for (text, part) in [
            ("[options]\ntemprature = 1", "temprature"),
            ("[models.a]\ncontxt = 1", "contxt"),
            ("context = 10", "2048"),
            ("[options]\nnum_ctx = 4096", "Use context"),
            ("[models.a.options]\nnum_predict = 5", "settings for a: num_predict"),
            ("[options]\ntop_p = 3", "top_p"),
            ("keep_alive = \"30 minutes\"", "30m"),
        ] {
            assert!(problem(text).contains(part), "{text}: {}", problem(text));
        }
    }

    #[test]
    fn thinking_must_suit_the_model() {
        let levels = [json!("low"), json!("high")];
        assert_eq!(Think::parse("high").problem(&levels), None);
        assert!(Think::parse("off").problem(&levels).unwrap().contains("It has: low, high."));
        assert!(Think::parse("high").problem(&[json!(true), json!(false)]).unwrap().contains("on, off"));
        assert_eq!(Think::parse("on").problem(&[]), None);
    }
}
