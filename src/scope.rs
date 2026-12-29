//! Keeps file tools inside the project folder.

use std::path::{Path, PathBuf};

/// Turns a path from the model into a real path inside `root`.
/// `root` must already be canonical. The file itself may not exist yet.
pub fn resolve(root: &Path, path: &str) -> Result<PathBuf, String> {
    let outside = || {
        format!(
            "{path} is outside the project folder. Use a relative path such as src/main.rs, or . for the project folder itself."
        )
    };
    let mut existing = root.join(path.trim());
    let mut missing = Vec::new();
    let mut full = loop {
        match existing.canonicalize() {
            Ok(real) => break real,
            // Something is there but cannot be followed: a dangling link, or no access.
            Err(e) if existing.symlink_metadata().is_ok() => {
                return Err(format!("{path} cannot be opened: {e}"));
            }
            Err(_) => {}
        }
        // `file_name` is None for `..`, which must not be applied textually.
        missing.push(existing.file_name().ok_or_else(outside)?.to_os_string());
        if !existing.pop() {
            return Err(outside());
        }
    };
    if !full.starts_with(root) {
        return Err(outside());
    }
    full.extend(missing.iter().rev());
    Ok(full)
}

/// The path as shown to the user and the model.
pub fn relative(root: &Path, path: &Path) -> String {
    let rel = path.strip_prefix(root).unwrap_or(path);
    if rel.as_os_str().is_empty() { ".".into() } else { rel.display().to_string() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn stays_inside_the_project() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().canonicalize().unwrap();
        let root = base.join("project");
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::create_dir(base.join("project-two")).unwrap();
        std::fs::write(base.join("secret"), "x").unwrap();
        symlink(base.join("secret"), root.join("link")).unwrap();
        symlink(base.join("nowhere"), root.join("dangling")).unwrap();
        symlink(&base, root.join("up")).unwrap();

        assert_eq!(resolve(&root, "src/new/a.rs").unwrap(), root.join("src/new/a.rs"));
        assert_eq!(resolve(&root, "src/../b.rs").unwrap(), root.join("b.rs"));
        assert_eq!(resolve(&root, ".").unwrap(), root);
        assert_eq!(resolve(&root, root.join("c").to_str().unwrap()).unwrap(), root.join("c"));
        for bad in
            ["../secret", "/etc/passwd", "link", "dangling", "up/secret", "up/new", "nope/../../x", "../project-two/x"]
        {
            assert!(resolve(&root, bad).is_err(), "{bad} should be refused");
        }
    }
}
