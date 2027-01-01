//! Material for `/init`, which writes instructions for a project.
//!
//! A small model that looks around by itself reads file after file until its
//! memory is full. So the app collects what matters and asks only for the text.

use std::fs;
use std::path::Path;

use crate::message::Message;
use crate::text::{clean, clip};
use crate::tools;

pub const FILE: &str = "AGENTS.md";

const DOCUMENTS: [(&str, usize); 11] = [
    ("README.md", 2_500),
    ("Cargo.toml", 1_500),
    ("package.json", 2_000),
    ("pyproject.toml", 2_000),
    ("go.mod", 500),
    ("Makefile", 1_500),
    ("justfile", 1_500),
    ("CMakeLists.txt", 1_500),
    ("pom.xml", 1_500),
    ("build.gradle", 1_500),
    ("CONTRIBUTING.md", 2_000),
];
const MAX_FILES: usize = 60;

/// The request for the text. It leaves out rules for working on the project,
/// because small models make them up, and a wrong one does harm in every later
/// conversation. At most about `max` bytes of it come from the project.
pub fn question(project: &Path, max: usize) -> Vec<Message> {
    let mut facts = String::new();
    for (name, size) in DOCUMENTS {
        if let Ok(text) = fs::read_to_string(project.join(name))
            && facts.len() + size < max
        {
            facts.push_str(&format!("<file name=\"{name}\">\n{}\n</file>\n\n", clip(clean(&text).trim(), size)));
        }
    }
    facts.push_str("Files, with the first comment in each:\n");
    for name in tools::files(project).iter().take(MAX_FILES) {
        let line = match first_comment(&project.join(name)) {
            Some(comment) => format!("{name}: {comment}\n"),
            None => format!("{name}\n"),
        };
        if facts.len() + line.len() > max {
            break;
        }
        facts.push_str(&line);
    }
    let text = format!(
        "{facts}\nWrite the file {FILE} for this project. Its reader is a programmer who will change this code, not \
         someone who uses the program. Use Markdown, at most 25 short lines in total, with exactly these three parts:\n\
         - what the project is, in one sentence\n\
         - the commands to build and test it\n\
         - where the important code is: the 5 to 10 most important files\n\
         Do not write rules or advice, and do not explain how to use the program. Only write what the text above says. \
         Reply with the contents of the file only."
    );
    vec![Message::system("You write short, exact instructions for software projects."), Message::user(text)]
}

/// The text of a comment in the first lines of a file.
fn first_comment(path: &Path) -> Option<String> {
    use std::io::Read;
    let mut start = Vec::new();
    fs::File::open(path).ok()?.take(1_000).read_to_end(&mut start).ok()?;
    let text = String::from_utf8_lossy(&start).into_owned();
    let marks = ["//!", "///", "//", "/**", "/*", "\"\"\"", "#", "--", ";;"];
    text.lines().take(5).map(str::trim).filter(|l| !l.starts_with("#!") && !l.starts_with("#[")).find_map(|line| {
        let mark = marks.iter().find(|m| line.starts_with(**m))?;
        let comment = line[mark.len()..].trim_end_matches("*/").trim_end_matches("\"\"\"").trim();
        (comment.len() > 8).then(|| clip(comment, 100))
    })
}

/// Removes a code block that models like to put around the whole answer.
pub fn unwrap(answer: &str) -> String {
    let text = answer.trim();
    let inside = text
        .strip_prefix("```markdown\n")
        .or_else(|| text.strip_prefix("```md\n"))
        .or_else(|| text.strip_prefix("```\n"))
        .and_then(|t| t.strip_suffix("```"));
    format!("{}\n", inside.unwrap_or(text).trim())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collects_what_matters_within_the_limit() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        fs::create_dir(p.join("src")).unwrap();
        fs::write(p.join("README.md"), format!("# Shop\n{}", "long ".repeat(2_000))).unwrap();
        fs::write(p.join("Cargo.toml"), "[package]\nname = \"shop\"\n").unwrap();
        fs::write(p.join("src/a.rs"), "//! Adds up prices.\nfn a() {}\n").unwrap();
        fs::write(p.join("src/b.py"), "#!/usr/bin/env python\n# Sends the bill by mail.\n").unwrap();
        fs::write(p.join("src/c.rs"), "#[derive(Debug)]\nstruct C;\n").unwrap();
        fs::write(p.join("photo.png"), [0xff; 20]).unwrap();
        let text = question(p, 20_000)[1].content.clone();
        for part in [
            "# Shop",
            "name = \"shop\"",
            "src/a.rs: Adds up prices.\n",
            "src/b.py: Sends the bill by mail.\n",
            "src/c.rs\n",
        ] {
            assert!(text.contains(part), "{part} not in {text}");
        }
        assert!(text.len() < 7_000, "{}", text.len());
        assert!(question(p, 1_000)[1].content.len() < 2_000);
    }

    #[test]
    fn removes_a_block_around_everything() {
        assert_eq!(unwrap("```markdown\n# A\n```\n"), "# A\n");
        assert_eq!(unwrap("# A\n```\nx\n```"), "# A\n```\nx\n```\n");
    }
}
