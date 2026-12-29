//! Files named in a message as `@path` or `@"path with spaces"`.

use std::sync::LazyLock;

use regex::Regex;

static MENTION: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"(?:^|[\s(])@(?:"([^"\n]+)"|([^\s"]+))"#).unwrap());

/// The paths mentioned in `text`, once each, in order.
pub fn find(text: &str) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    for c in MENTION.captures_iter(text) {
        let path = match (c.get(1), c.get(2)) {
            (Some(quoted), _) => quoted.as_str(),
            // Punctuation after a path belongs to the sentence.
            (_, Some(plain)) => plain.as_str().trim_end_matches([',', '.', ';', ':', '!', '?', ')', '\'', '`']),
            _ => continue,
        };
        if !path.is_empty() && !found.iter().any(|f| f == path) {
            found.push(path.to_string());
        }
    }
    found
}

/// Whether a mention that matches no file was probably meant as one, unlike
/// `@dataclass` or `@someone`.
pub fn looks_like_path(name: &str) -> bool {
    name.contains(['/', '.'])
}

/// How to write a path as a mention.
pub fn quote(path: &str) -> String {
    if path.contains(char::is_whitespace) { format!("@\"{path}\"") } else { format!("@{path}") }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_paths_in_a_sentence() {
        let text = "compare @src/a.rs, (@b.rs) and @\"my file.md\". Then @src/a.rs? me@x.com @ @src/";
        assert_eq!(find(text), ["src/a.rs", "b.rs", "my file.md", "src/"]);
        assert_eq!(find("@a\n@b"), ["a", "b"]);
        assert!(find("no mentions").is_empty());
        assert_eq!(find(&quote("my file.md")), ["my file.md"]);
        assert_eq!(quote("a.rs"), "@a.rs");
    }
}
