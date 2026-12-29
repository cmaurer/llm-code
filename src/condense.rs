//! Leaves routine lines out of command output, so results and errors stand out.

use std::sync::LazyLock;

use regex::Regex;

/// Progress lines from cargo, and tests that passed or were skipped.
static ROUTINE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"^\s*(Compiling|Checking|Downloading|Downloaded|Fresh|Updating|Locking|Adding|Blocking|Documenting) \S",
        r"|^\s*(Running (unittests |tests/|`)|Doc-tests |Finished `)",
        r"|^test .+ \.\.\. (ok|ignored.*)$",
        r"|^running \d+ tests?$",
        r"|^test result: ok\. 0 passed",
        r"|^\S+::\S+ PASSED\b",
    ))
    .unwrap()
});

pub fn condense(output: &str) -> String {
    let mut lines: Vec<String> = Vec::new();
    let mut routine = 0;
    let mut repeats = 0;
    for line in output.lines() {
        let line = line.trim_end();
        if ROUTINE.is_match(line) {
            routine += 1;
        } else if lines.last().is_some_and(|l| l == line) {
            repeats += usize::from(!line.is_empty());
        } else {
            note_repeats(&mut lines, &mut repeats);
            // Dropping lines must not leave blank ones stacked up at the start.
            if !(line.is_empty() && lines.is_empty()) {
                lines.push(line.to_string());
            }
        }
    }
    note_repeats(&mut lines, &mut repeats);
    if routine > 0 {
        lines.push(format!("({routine} routine lines left out)"));
    }
    lines.join("\n")
}

fn note_repeats(lines: &mut Vec<String>, repeats: &mut usize) {
    if *repeats > 0 {
        lines.push(format!("(previous line repeated {repeats} more times)"));
        *repeats = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn passing_tests_shrink_to_their_result() {
        let out = "   Compiling shop v0.1.0 (/x)\n    Finished `test` profile [unoptimized] target(s) in 1s\n     Running unittests src/lib.rs (target/x)\n\nrunning 2 tests\ntest a::b ... ok\ntest c ... ignored, slow\n\ntest result: ok. 1 passed; 0 failed; 1 ignored\n\n   Doc-tests shop\n\nrunning 0 tests\n\ntest result: ok. 0 passed; 0 failed\n";
        assert_eq!(
            condense(out).trim(),
            "test result: ok. 1 passed; 0 failed; 1 ignored\n\n(9 routine lines left out)"
        );
    }

    #[test]
    fn failures_and_warnings_are_kept_whole() {
        let out = "test a ... FAILED\nwarning: unused variable: `x`\n --> src/lib.rs:3:9\nerror[E0308]: mismatched types\nthread 'a' panicked at src/lib.rs:9:5:\nassertion `left == right` failed\n  left: 1\n right: 2\ntest result: FAILED. 0 passed; 1 failed";
        assert_eq!(condense(out), out);
    }

    #[test]
    fn repeated_lines_are_counted() {
        assert_eq!(
            condense("x\ny\ny\ny\nz\nz"),
            "x\ny\n(previous line repeated 2 more times)\nz\n(previous line repeated 1 more times)"
        );
        assert_eq!(condense("fn main() {\n    a();\n}"), "fn main() {\n    a();\n}");
        assert_eq!(condense(""), "");
    }
}
