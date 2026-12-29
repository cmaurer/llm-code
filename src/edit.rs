//! Replacing one piece of text, forgiving the mistakes small models make.

use std::sync::LazyLock;

use regex::Regex;
use similar::TextDiff;

static NUMBERED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\s*\d+(?:\t|: ?| ?\| ?)").unwrap());

/// Replaces the single place where `old` occurs in `content` with `new`.
/// The error is written for the model and says how to recover.
pub fn apply(content: &str, old: &str, new: &str) -> Result<String, String> {
    // Models write \n. Match on that, then restore a file that uses \r\n throughout.
    let crlf = content.contains("\r\n") && content.matches('\n').count() == content.matches("\r\n").count();
    if crlf {
        let unix = |s: &str| s.replace("\r\n", "\n");
        return replace(&unix(content), &unix(old), &unix(new)).map(|s| s.replace('\n', "\r\n"));
    }
    replace(content, old, new)
}

fn replace(content: &str, old: &str, new: &str) -> Result<String, String> {
    if old.trim().is_empty() {
        return Err("old_text is empty. Copy the exact lines to replace from the file.".into());
    }
    if old == new {
        return Err("old_text and new_text are the same, so nothing would change.".into());
    }
    if let Some(done) = exact(content, old, new)? {
        return Ok(done);
    }
    let bare = strip_numbers(old);
    let old = bare.as_deref().unwrap_or(old);
    let stripped_new = if bare.is_some() { strip_numbers(new) } else { None };
    let new = stripped_new.as_deref().unwrap_or(new);
    if bare.is_some()
        && let Some(done) = exact(content, old, new)?
    {
        return Ok(done);
    }
    by_line(content, old, new)
}

fn exact(content: &str, old: &str, new: &str) -> Result<Option<String>, String> {
    let lines: Vec<usize> =
        content.match_indices(old).map(|(i, _)| content[..i].matches('\n').count() + 1).collect();
    match lines.len() {
        0 => Ok(None),
        1 => Ok(Some(content.replacen(old, new, 1))),
        _ => Err(ambiguous(&lines)),
    }
}

fn ambiguous(lines: &[usize]) -> String {
    let shown: Vec<_> = lines.iter().take(5).map(usize::to_string).collect();
    format!(
        "old_text occurs {} times (lines {}). Include more surrounding lines so it matches only one place.",
        lines.len(),
        shown.join(", ")
    )
}

/// Removes line numbers copied from `read_file`, if every line has one.
fn strip_numbers(s: &str) -> Option<String> {
    let mut lines = s.lines().filter(|l| !l.trim().is_empty()).peekable();
    lines.peek()?;
    lines.all(|l| NUMBERED.is_match(l)).then(|| {
        let bare: Vec<_> = s.lines().map(|l| NUMBERED.replace(l, "")).collect();
        bare.join("\n") + if s.ends_with('\n') { "\n" } else { "" }
    })
}

fn indent(line: &str) -> &str {
    &line[..line.len() - line.trim_start().len()]
}

/// Compares whole lines ignoring outer whitespace, and re-indents the replacement.
fn by_line(content: &str, old: &str, new: &str) -> Result<String, String> {
    let file: Vec<&str> = content.split_inclusive('\n').collect();
    let mut want: Vec<&str> = old.lines().collect();
    while want.first().is_some_and(|l| l.trim().is_empty()) {
        want.remove(0);
    }
    while want.last().is_some_and(|l| l.trim().is_empty()) {
        want.pop();
    }
    let hits: Vec<usize> = file
        .windows(want.len())
        .enumerate()
        .filter(|(_, w)| w.iter().zip(&want).all(|(a, b)| a.trim() == b.trim()))
        .map(|(i, _)| i)
        .collect();
    let start = match hits[..] {
        [] => {
            let mut error = not_found(&file, want[0]);
            if want.len() > 3 {
                error.push_str(
                    "\nDo not send the same edit again. Use only 1 to 3 lines as old_text. To add code, \
                     use one existing line as old_text, and put that line plus the new code in new_text.",
                );
            }
            return Err(error);
        }
        [one] => one,
        _ => return Err(ambiguous(&hits.iter().map(|i| i + 1).collect::<Vec<_>>())),
    };
    let matched = &file[start..start + want.len()];
    let Some((file_indent, old_indent)) = shift(matched, &want) else {
        return Err(format!(
            "old_text matches line {} but its indentation differs from the file. Copy the lines exactly:\n{}",
            start + 1,
            matched.concat()
        ));
    };
    let mut middle: Vec<String> = new
        .trim_matches('\n')
        .lines()
        .map(|l| match l.trim() {
            "" => String::new(),
            _ => format!("{file_indent}{}", l.strip_prefix(old_indent).unwrap_or(l.trim_start())),
        })
        .collect();
    if new.trim().is_empty() {
        middle.clear();
    }
    let mut middle = middle.join("\n");
    if !middle.is_empty() && matched.last().is_some_and(|l| l.ends_with('\n')) {
        middle.push('\n');
    }
    Ok(file[..start].concat() + &middle + &file[start + want.len()..].concat())
}

/// The one indentation change that turns every `old` line into its file line.
fn shift<'a>(file: &[&'a str], old: &[&'a str]) -> Option<(&'a str, &'a str)> {
    let pairs: Vec<_> =
        file.iter().zip(old).filter(|(_, o)| !o.trim().is_empty()).map(|(f, o)| (indent(f), indent(o))).collect();
    let (mut f, mut o) = *pairs.first()?;
    while let (Some(a), Some(b)) = (f.chars().last(), o.chars().last())
        && a == b
    {
        f = &f[..f.len() - 1];
        o = &o[..o.len() - 1];
    }
    pairs
        .iter()
        .all(|(a, b)| matches!((a.strip_prefix(f), b.strip_prefix(o)), (Some(x), Some(y)) if x == y))
        .then_some((f, o))
}

fn not_found(file: &[&str], wanted: &str) -> String {
    let score = |l: &str| TextDiff::from_chars(l.trim(), wanted.trim()).ratio();
    let best = file
        .iter()
        .enumerate()
        .take(5_000)
        .map(|(i, l)| (i, score(&crate::text::clip(l, 200))))
        .max_by(|a, b| a.1.total_cmp(&b.1));
    match best {
        Some((i, s)) if s > 0.5 => {
            let from = i.saturating_sub(2);
            let near = file[from..(i + 4).min(file.len())].concat();
            format!("old_text was not found. The closest lines, starting at line {}, are:\n{near}", from + 1)
        }
        _ => "old_text was not found. Use read_file to see the current contents.".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SRC: &str = "fn a() {\n    one();\n    two();\n}\n\nfn b() {\n    one();\n}\n";

    #[test]
    fn exact_match() {
        assert_eq!(apply(SRC, "    two();", "    three();").unwrap(), SRC.replace("two", "three"));
    }

    #[test]
    fn ambiguous_match_is_refused() {
        let e = apply(SRC, "one();", "x();").unwrap_err();
        assert!(e.contains("2 times (lines 2, 7)"), "{e}");
    }

    #[test]
    fn copied_line_numbers_are_ignored() {
        let out = apply(SRC, "2\t    one();\n3\t    two();", "2\t    one();\n3\t    x();").unwrap();
        assert_eq!(out, SRC.replace("two", "x"));
    }

    #[test]
    fn missing_indentation_is_restored() {
        let out = apply(SRC, "one();\ntwo();\n", "one();\nif x {\n    two();\n}\n").unwrap();
        assert_eq!(out, SRC.replace("    two();\n", "    if x {\n        two();\n    }\n"));
    }

    #[test]
    fn dedent_inside_the_match() {
        let src = "    if x:\n        a()\n    b()\n";
        assert_eq!(apply(src, "if x:\n    a()\nb()", "b()").unwrap(), "    b()\n");
        let from_deep = apply(src, "    a()\nb()", "    a()\nc()").unwrap();
        assert_eq!(from_deep, "    if x:\n        a()\n    c()\n");
    }

    #[test]
    fn flattened_indentation_is_refused() {
        let e = apply("if x:\n    a()\n", "if x:\na()", "if y:\na()").unwrap_err();
        assert!(e.contains("indentation differs"), "{e}");
    }

    #[test]
    fn crlf_is_kept() {
        assert_eq!(apply("a\r\nb\r\nc\r\n", "a\nb", "a\nx").unwrap(), "a\r\nx\r\nc\r\n");
    }

    #[test]
    fn missing_text_shows_the_closest_lines() {
        let e = apply(SRC, "    tow();", "x").unwrap_err();
        assert!(e.contains("two();"), "{e}");
        let long = apply(SRC, "fn b() {\n    one();\n}\nfn a() {\n", "x").unwrap_err();
        assert!(long.contains("only 1 to 3 lines") && !e.contains("only 1 to 3 lines"), "{long}");
        assert!(apply(SRC, "", "x").unwrap_err().contains("empty"));
        assert!(apply(SRC, "two", "two").is_err());
    }

    #[test]
    fn deleting_and_odd_sizes() {
        assert_eq!(apply("a\n  b\nc\n", "b  ", "").unwrap(), "a\nc\n");
        assert!(apply("a", "x\ny\nz", "q").is_err());
        assert!(apply("", "x", "y").is_err());
        assert_eq!(apply("\té\n x", "é ", "ü").unwrap(), "\tü\n x");
    }
}
