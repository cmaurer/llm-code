//! Settings from `~/.config/llm-code/config.toml`.

use std::fs;
use std::io;
use std::path::Path;

use serde::Deserialize;

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub model: Option<String>,
    pub ollama_url: String,
    /// Context window in tokens.
    pub context: usize,
    /// Seconds before a command is stopped.
    pub command_timeout: u64,
}

impl Default for Config {
    fn default() -> Self {
        Self { model: None, ollama_url: "http://localhost:11434".into(), context: 8192, command_timeout: 120 }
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

    pub fn check(&self) -> Result<(), String> {
        if self.context < 2048 {
            return Err("The context size must be at least 2048 tokens.".into());
        }
        if self.command_timeout == 0 {
            return Err("The command timeout must be at least 1 second.".into());
        }
        Ok(())
    }
}

/// Records the chosen model in a config that has none, keeping the rest as is.
pub fn save_model(path: &Path, model: &str) -> io::Result<()> {
    let old = match fs::read_to_string(path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        old => old.unwrap_or_default(),
    };
    if let Some(folder) = path.parent() {
        fs::create_dir_all(folder)?;
    }
    fs::write(path, format!("model = {}\n{old}", toml::Value::from(model)))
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
        assert_eq!((c.model.as_deref(), c.context), (Some("x\"y:1b"), 4096));
        assert!(fs::read_to_string(&path).unwrap().contains("# mine"));
        fs::write(&path, "contxt = 1").unwrap();
        assert!(Config::load(&path).unwrap_err().contains("contxt"));
        assert!(Config { context: 10, ..Config::default() }.check().is_err());
    }
}
