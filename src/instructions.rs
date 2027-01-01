//! Instruction files for the model, found the way Claude Code finds them:
//! `CLAUDE.md` in the home folder, in the folders above the project and in the
//! project, or `AGENTS.md` where there is no `CLAUDE.md`.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use regex::Regex;

use crate::text::clip;

const USER: &str = "~/.claude/CLAUDE.md";
const CLAUDE: [&str; 3] = ["CLAUDE.md", ".claude/CLAUDE.md", "CLAUDE.local.md"];
const AGENTS: [&str; 2] = ["AGENTS.md", ".claude/AGENTS.md"];
const IMPORT_DEPTH: usize = 4;
/// A shorter piece than this is not worth keeping.
const SMALLEST: usize = 200;

static IMPORT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"(?:^|\s)@((?:\\ |[^\s"])+)"#).unwrap());
static CODE: LazyLock<Regex> = LazyLock::new(|| Regex::new("`[^`]*`").unwrap());

#[derive(Debug, Default)]
pub struct Instructions {
    /// For the system prompt. The most specific instructions come last.
    pub text: String,
    /// The files in use.
    pub names: Vec<String>,
    pub notices: Vec<String>,
}

/// The files in `project` itself that hold instructions, for `/init`.
pub fn existing(project: &Path) -> Option<&'static str> {
    CLAUDE.iter().take(2).chain(&AGENTS).copied().find(|name| project.join(name).exists())
}

/// Reads all instructions, at most `max` characters. When that is too little,
/// the files closest to the project are kept. `project` must be canonical.
pub fn load(project: &Path, home: &Path, max: usize) -> Instructions {
    let home = home.canonicalize().unwrap_or_else(|_| home.to_path_buf());
    let user = home.join(".claude/CLAUDE.md");
    let mut loader = Loader { seen: HashSet::new(), notices: Vec::new() };
    let mut sections = Vec::new();
    if let Some(text) = loader.read(&user, None, 0) {
        sections.push((USER.to_string(), text));
    }
    let found = sections.len();
    for names in [&CLAUDE[..], &AGENTS[..]] {
        let folders: Vec<_> = project.ancestors().filter(|f| f.parent().is_some()).enumerate().collect();
        for (up, folder) in folders.into_iter().rev() {
            for name in names {
                if let Some(text) = loader.read(&folder.join(name), Some(folder), 0) {
                    sections.push((format!("{}{name}", "../".repeat(up)), text));
                }
            }
        }
        if sections.len() > found {
            break;
        }
    }

    let mut out = Instructions { notices: loader.notices, ..Default::default() };
    let mut left = max;
    let mut kept = Vec::new();
    for (name, text) in sections.into_iter().rev() {
        let size = text.chars().count();
        if size > left && left < SMALLEST {
            out.notices.push(format!("{name} is not used, because the instructions are too long together."));
            continue;
        }
        if size > left {
            out.notices.push(format!("{name} is long, so only the first {left} characters are used."));
        }
        let whose = if name == USER { "My instructions for all projects" } else { "Project instructions" };
        kept.push(format!("\n\n{whose} from {name}:\n{}", clip(&text, left)));
        out.names.push(name);
        left = left.saturating_sub(size);
    }
    kept.reverse();
    out.names.reverse();
    out.text = kept.concat();
    out
}

struct Loader {
    seen: HashSet<PathBuf>,
    notices: Vec<String>,
}

impl Loader {
    /// The text of a file, followed by the files it imports. Imports must be
    /// inside `root`, if there is one.
    fn read(&mut self, path: &Path, root: Option<&Path>, depth: usize) -> Option<String> {
        let real = path.canonicalize().ok().filter(|p| p.is_file())?;
        if self.seen.contains(&real) {
            return None;
        }
        let (mut text, imports) = parse(&fs::read_to_string(&real).ok()?);
        self.seen.insert(real);
        for name in imports {
            let target = match name.strip_prefix("~/") {
                Some(rest) => std::env::home_dir()?.join(rest),
                None => path.parent()?.join(&name),
            };
            let Ok(real) = target.canonicalize() else {
                if name.ends_with(".md") {
                    self.notices.push(format!("{}: there is no file {name} to import.", path.display()));
                }
                continue;
            };
            if root.is_some_and(|r| !real.starts_with(r)) {
                // The project may come from someone else.
                self.notices.push(format!("{} may not import {name}, which is outside its folder.", path.display()));
            } else if depth < IMPORT_DEPTH
                && let Some(more) = self.read(&target, root, depth + 1)
            {
                text.push_str(&format!("\n\nFrom {name}:\n{more}"));
            }
        }
        (!text.is_empty()).then_some(text)
    }
}

/// The text without HTML comments that stand on their own, and the files it
/// imports with `@path`. Code is left alone.
fn parse(text: &str) -> (String, Vec<String>) {
    let text = text.trim_start_matches('\u{feff}').replace("\r\n", "\n");
    let (mut out, mut imports) = (Vec::new(), Vec::new());
    let mut fence: Option<&str> = None;
    let mut comment = false;
    for line in text.lines() {
        let start = line.trim_start();
        if let Some(mark) = fence {
            if start.starts_with(mark) {
                fence = None;
            }
        } else if comment || start.starts_with("<!--") {
            let end = line.split_once("-->");
            comment = end.is_none();
            if let Some((_, rest)) = end
                && !rest.trim().is_empty()
            {
                out.push(rest);
            }
            continue;
        } else if let Some(mark) = ["```", "~~~"].into_iter().find(|m| start.starts_with(m)) {
            fence = Some(mark);
        } else {
            let prose = CODE.replace_all(line, "``");
            for c in IMPORT.captures_iter(&prose) {
                let name = c[1].trim_end_matches([',', '.', ';', ':', '!', '?', ')']).replace("\\ ", " ");
                if !name.is_empty() && !imports.contains(&name) {
                    imports.push(name);
                }
            }
        }
        out.push(line);
    }
    (out.join("\n").trim().to_string(), imports)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Folders {
        _dir: tempfile::TempDir,
        home: PathBuf,
        project: PathBuf,
    }

    fn folders(files: &[(&str, &str)]) -> Folders {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().canonicalize().unwrap();
        let project = home.join("work/app");
        fs::create_dir_all(&project).unwrap();
        for (name, text) in files {
            let path = home.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        Folders { _dir: dir, home, project }
    }

    fn names(files: &[(&str, &str)]) -> Vec<String> {
        let f = folders(files);
        load(&f.project, &f.home, 3_000).names
    }

    #[test]
    fn general_instructions_come_before_specific_ones() {
        let all = [
            (".claude/CLAUDE.md", "u"),
            ("work/CLAUDE.md", "above"),
            ("work/app/CLAUDE.local.md", "l"),
            ("work/app/CLAUDE.md", "p"),
            ("work/app/AGENTS.md", "a"),
        ];
        assert_eq!(names(&all), ["~/.claude/CLAUDE.md", "../CLAUDE.md", "CLAUDE.md", "CLAUDE.local.md"]);
        assert_eq!(names(&[("work/app/.claude/CLAUDE.md", "x")]), [".claude/CLAUDE.md"]);
    }

    #[test]
    fn agents_md_is_used_only_without_a_claude_md() {
        let agents = ("work/app/AGENTS.md", "a");
        assert_eq!(names(&[agents, ("work/AGENTS.md", "b")]), ["../AGENTS.md", "AGENTS.md"]);
        assert_eq!(names(&[agents, (".claude/CLAUDE.md", "u")]), ["~/.claude/CLAUDE.md", "AGENTS.md"]);
        assert_eq!(names(&[agents, ("work/CLAUDE.md", "c")]), ["../CLAUDE.md"]);
        assert!(names(&[]).is_empty());
    }

    #[test]
    fn follows_imports_inside_the_folder() {
        let f = folders(&[
            (
                "work/app/CLAUDE.md",
                "See @docs/a.md, and `@docs/code.md`.\n```\n@docs/code.md\n```\n@../../secret.md @gone.md",
            ),
            ("work/app/docs/a.md", "AAA @my\\ b.md @a.md @someone"),
            ("work/app/docs/my b.md", "BBB"),
            ("work/app/docs/code.md", "CODE"),
            ("secret.md", "SECRET"),
        ]);
        let found = load(&f.project, &f.home, 3_000);
        assert!(found.text.contains("From docs/a.md:\nAAA") && found.text.contains("From my b.md:\nBBB"), "{found:?}");
        assert!(!found.text.contains("SECRET") && !found.text.contains("CODE"), "{found:?}");
        assert_eq!(found.notices.len(), 2, "{found:?}");
        // Files of the user may import from anywhere.
        let f = folders(&[(".claude/CLAUDE.md", "@../secret.md"), ("secret.md", "SECRET")]);
        assert!(load(&f.project, &f.home, 3_000).text.contains("SECRET"));
    }

    #[test]
    fn comments_are_removed_but_not_from_code() {
        let text = "a\n<!-- one\n@x.md -->\nb <!-- kept -->\n```\n<!-- code -->\n```\n<!-- x --> c";
        assert_eq!(parse(text), ("a\nb <!-- kept -->\n```\n<!-- code -->\n```\n c".into(), vec![]));
    }

    #[test]
    fn the_closest_files_get_the_space() {
        let long = "x".repeat(900);
        let f = folders(&[(".claude/CLAUDE.md", &long), ("work/CLAUDE.md", &long), ("work/app/CLAUDE.md", &long)]);
        let found = load(&f.project, &f.home, 1_500);
        assert_eq!(found.names, ["../CLAUDE.md", "CLAUDE.md"]);
        assert!(
            found.notices[0].contains("../CLAUDE.md is long") && found.notices[1].contains("not used"),
            "{found:?}"
        );
        assert!(found.text.len() < 1_700);
    }
}
