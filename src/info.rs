//! What `/info` shows: the settings in use, and where each one comes from.

use serde_json::{Value, json};

use crate::config::{Config, MAX_TEMPERATURE, Settings, Think};
use crate::ollama::ModelInfo;

/// Settings of the model that the app replaces, or that say little to a user.
const HIDDEN: [&str; 3] = ["num_ctx", "num_predict", "stop"];

/// One line for each setting: its name, value and source.
///
/// `used` is what is sent to Ollama, `limit` the context it really gives, and
/// `info` what it says about the model, if it could be asked.
pub fn model_settings(
    config: &Config,
    model: &str,
    used: &Settings,
    limit: usize,
    info: Option<&ModelInfo>,
) -> Vec<(String, String)> {
    let mut rows = vec![("model".into(), model.to_string())];
    let mut add = |name: &str, value: String, source: &str| rows.push((name.into(), format!("{value}  ({source})")));

    let source = config.source(model, |c| c.context.is_some()).unwrap_or("default");
    if limit < used.context {
        let source = format!("Ollama gives less than the {} asked for, {source}", used.context);
        add("context", format!("{limit} tokens"), &source);
    } else {
        add("context", format!("{} tokens", used.context), source);
    }

    let own = info.and_then(|i| i.thinking_default.clone()).and_then(|v| serde_json::from_value::<Think>(v).ok());
    match (&used.think, config.source(model, |c| c.think.is_some())) {
        (Some(think), source) => add("think", think.to_string(), source.unwrap_or("this chat")),
        (None, Some(_)) => add("think", "ignored".into(), "this model cannot think first"),
        (None, None) => match own {
            Some(own) => add("think", own.to_string(), "the model's own"),
            None => add("think", "not set".into(), "up to the model"),
        },
    }

    match (&used.keep_alive, config.source(model, |c| c.keep_alive.is_some())) {
        (Some(time), source) => add("keep_alive", plain(&json!(time)), source.unwrap_or("default")),
        _ => add("keep_alive", "not set".into(), "up to Ollama, usually 5m"),
    }

    for (name, value) in &used.options {
        let source = match config.source(model, |c| c.sets_option(name)) {
            Some(source) => source.to_string(),
            // Only the temperature is ever set by the app itself.
            None => match info.and_then(|i| i.temperature()) {
                Some(own) => format!("the model's own is {own}; above {MAX_TEMPERATURE} only if you set it"),
                None => "default".into(),
            },
        };
        add(name, plain(value), &source);
    }
    for (name, value) in info.map_or(&[][..], |i| &i.parameters) {
        if !HIDDEN.contains(&name.as_str()) && !used.options.contains_key(name) {
            add(name, value.clone(), "the model's own");
        }
    }
    rows
}

/// Text without quotes, anything else as JSON.
fn plain(value: &Value) -> String {
    value.as_str().map_or_else(|| value.to_string(), String::from)
}

/// Lines up the values.
pub fn table(rows: &[(String, String)]) -> String {
    let width = rows.iter().map(|(name, _)| name.chars().count()).max().unwrap_or(0);
    rows.iter().map(|(name, value)| format!("{name:width$}  {value}")).collect::<Vec<_>>().join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILE: &str = r#"
keep_alive = "30m"
think = true
[models."a:1b"]
context = 16384
think = false
[models."a:1b".options]
top_k = 10
stop = ["END"]
"#;

    fn model(temperature: &str) -> ModelInfo {
        let parameters = [("temperature", temperature), ("top_k", "50"), ("top_p", "0.9"), ("stop", "x")];
        ModelInfo {
            tools: true,
            cloud: false,
            thinking: vec![],
            thinking_default: Some(json!(true)),
            parameters: parameters.map(|(n, v)| (n.to_string(), v.to_string())).to_vec(),
        }
    }

    fn show(config: &Config, name: &str, info: Option<&ModelInfo>) -> String {
        let mut used = config.settings(name);
        used.limit_temperature(info.and_then(ModelInfo::temperature));
        table(&model_settings(config, name, &used, used.context, info))
    }

    #[test]
    fn says_where_each_setting_comes_from() {
        let mut config: Config = toml::from_str(FILE).unwrap();
        let expected = "\
model        a:1b
context      16384 tokens  (settings for this model)
think        off  (settings for this model)
keep_alive   30m  (general settings)
stop         [\"END\"]  (settings for this model)
temperature  0.2  (the model's own is 0.9; above 0.2 only if you set it)
top_k        10  (settings for this model)
top_p        0.9  (the model's own)";
        assert_eq!(show(&config, "a:1b", Some(&model("0.9"))), expected);

        config.chosen.think = Some(Think::Switch(true));
        let text = show(&config, "a:1b", Some(&model("0.1")));
        assert!(text.contains("on  (chosen for this run)") && text.contains("0.1  (the model's own)"), "{text}");
    }

    #[test]
    fn works_without_settings_or_an_answer_from_ollama() {
        let config = Config::default();
        let text = show(&config, "a:1b", None);
        for part in ["8192 tokens  (default)", "not set  (up to the model)", "up to Ollama", "0.2  (default)"] {
            assert!(text.contains(part), "{part} not in {text}");
        }
        assert!(show(&config, "a:1b", Some(&model("0.1"))).contains("think        on  (the model's own)"));
        let used = config.settings("a:1b");
        let text = table(&model_settings(&config, "a:1b", &used, 4096, None));
        assert!(text.contains("4096 tokens  (Ollama gives less than the 8192 asked for, default)"), "{text}");
    }

    #[test]
    fn a_setting_the_model_refused_is_shown_as_ignored() {
        let config: Config = toml::from_str("think = true").unwrap();
        let used = Settings { think: None, ..config.settings("a:1b") };
        assert!(table(&model_settings(&config, "a:1b", &used, 8192, None)).contains("cannot think first"));
    }
}
