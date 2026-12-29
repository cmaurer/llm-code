//! Making untrusted text safe to show, and keeping long output short.

use std::collections::VecDeque;
use std::sync::LazyLock;

use regex::Regex;

static ANSI: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\x1b(?:\[[0-?]*[ -/]*[@-~]|\][^\x07\x1b]*(?:\x07|\x1b\\)?|[@-Z\\-_])").unwrap()
});

/// Characters that could move the cursor, hide text or reorder it on screen.
fn is_unsafe(c: char) -> bool {
    (c.is_control() && c != '\n' && c != '\t')
        || matches!(c, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

/// Drops unsafe characters. Works on partial text, so it suits streaming.
pub fn safe(s: &str) -> String {
    s.chars().filter(|c| !is_unsafe(*c)).collect()
}

/// Removes whole terminal escape sequences, then any other unsafe characters.
pub fn clean(s: &str) -> String {
    let s = s.replace("\r\n", "\n").replace('\r', "\n");
    safe(&ANSI.replace_all(&s, ""))
}

/// Shows unsafe characters as escapes, so an approval prompt hides nothing.
pub fn visible(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if is_unsafe(c) {
            out.extend(c.escape_unicode());
        } else {
            out.push(c);
        }
    }
    out
}

/// At most `max` characters of `s`, marked when cut.
pub fn clip(s: &str, max: usize) -> String {
    match s.char_indices().nth(max) {
        Some((i, _)) => format!("{}...", &s[..i]),
        None => s.to_string(),
    }
}

/// Keeps the beginning and end of a byte stream in bounded memory.
pub struct HeadTail {
    half: usize,
    head: Vec<u8>,
    tail: VecDeque<u8>,
    omitted: usize,
}

impl HeadTail {
    pub fn new(cap: usize) -> Self {
        Self { half: cap / 2, head: Vec::new(), tail: VecDeque::new(), omitted: 0 }
    }

    pub fn push(&mut self, bytes: &[u8]) {
        let room = (self.half - self.head.len()).min(bytes.len());
        self.head.extend_from_slice(&bytes[..room]);
        self.tail.extend(&bytes[room..]);
        let extra = self.tail.len().saturating_sub(self.half);
        self.tail.drain(..extra);
        self.omitted += extra;
    }

    pub fn finish(mut self) -> String {
        let tail = self.tail.make_contiguous();
        if self.omitted == 0 {
            self.head.extend_from_slice(tail);
            return clean(&String::from_utf8_lossy(&self.head));
        }
        format!(
            "{}\n[... {} bytes left out ...]\n{}",
            clean(&String::from_utf8_lossy(&self.head)),
            self.omitted,
            clean(&String::from_utf8_lossy(tail))
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_removes_escape_sequences() {
        assert_eq!(clean("\x1b[31mred\x1b[0m\r\nnext\x07"), "red\nnext");
        assert_eq!(clean("\x1b]0;title\x07x"), "x");
    }

    #[test]
    fn visible_exposes_hidden_characters() {
        assert_eq!(visible("rm x\r\x1b[2Kls"), "rm x\\u{d}\\u{1b}[2Kls");
        assert_eq!(visible("a\u{202e}b"), "a\\u{202e}b");
        assert_eq!(visible("a\tb\nc"), "a\tb\nc");
    }

    #[test]
    fn head_tail_keeps_both_ends() {
        let mut h = HeadTail::new(8);
        for b in b"0123456789abcdef" {
            h.push(&[*b]);
        }
        let s = h.finish();
        assert!(s.starts_with("0123\n") && s.ends_with("\ncdef"), "{s}");
        assert!(s.contains("8 bytes"));
        let mut short = HeadTail::new(8);
        short.push(b"012345");
        assert_eq!(short.finish(), "012345");
    }
}
