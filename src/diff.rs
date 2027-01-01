//! What has changed in the project since its last Git commit, for `/diff`.

use std::path::Path;
use std::process::Command;

/// Runs Git without anything a project's own Git settings could make it start.
fn git(project: &Path, args: &[&str]) -> Result<Option<String>, String> {
    let out = Command::new("git")
        .args(["--no-pager", "-c", "core.fsmonitor=false"])
        .args(args)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .current_dir(project)
        .output()
        .map_err(|e| format!("Could not run git: {e}"))?;
    Ok(out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned()))
}

/// The changes as a diff, followed by the names of new files. Empty if none.
pub fn changes(project: &Path) -> Result<String, String> {
    if git(project, &["rev-parse", "--is-inside-work-tree"])?.is_none() {
        return Err("This folder is not in a Git repository, so there is nothing to compare with.".into());
    }
    let mut args = vec!["diff", "--no-ext-diff", "--no-textconv", "--no-color", "--relative"];
    // Before the first commit there is no HEAD.
    args.push(if git(project, &["rev-parse", "--verify", "-q", "HEAD"])?.is_some() { "HEAD" } else { "--cached" });
    args.extend(["--", "."]);
    let mut text = git(project, &args)?.ok_or("Git could not compare the files.")?;
    let new = git(project, &["ls-files", "--others", "--exclude-standard"])?.unwrap_or_default();
    if !new.is_empty() {
        let names: Vec<_> = new.lines().map(|n| format!("  {n}")).collect();
        text.push_str(&format!("New files, not added to Git yet:\n{}\n", names.join("\n")));
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn shows_edits_and_new_files() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        assert!(changes(p).unwrap_err().contains("not in a Git"));
        let run = |args: &[&str]| {
            let id = ["-c", "user.name=t", "-c", "user.email=t@example.com", "-c", "commit.gpgsign=false"];
            assert!(Command::new("git").args(id).args(args).current_dir(p).output().unwrap().status.success());
        };
        run(&["init", "-q"]);
        fs::write(p.join("a.txt"), "one\n").unwrap();
        assert!(changes(p).unwrap().contains("  a.txt")); // no commit yet
        run(&["add", "."]);
        run(&["commit", "-qm", "x"]);
        assert_eq!(changes(p).unwrap(), "");
        // A program set by the project must not run.
        run(&["config", "diff.external", "touch ran"]);
        fs::write(p.join("a.txt"), "two\n").unwrap();
        fs::write(p.join("b.txt"), "").unwrap();
        let text = changes(p).unwrap();
        assert!(text.contains("-one\n+two\n") && text.ends_with("  b.txt\n"), "{text}");
        assert!(!p.join("ran").exists());
    }
}
