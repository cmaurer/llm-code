//! Keeping the conversation within the model's context window.

use crate::message::Message;

/// Estimates token counts, corrected by the counts Ollama reports.
pub struct Meter {
    overhead: usize,
    scale: f64,
}

impl Meter {
    /// `overhead` is text sent with every request besides messages, in bytes.
    pub fn new(overhead: usize) -> Self {
        Self { overhead, scale: 1.0 }
    }

    fn raw(&self, messages: &[Message]) -> f64 {
        let bytes: usize = messages.iter().map(size).sum();
        (bytes + self.overhead) as f64 / 3.5
    }

    pub fn estimate(&self, messages: &[Message]) -> usize {
        (self.raw(messages) * self.scale).ceil() as usize
    }

    /// Learns from the real token count of a request that sent `messages`.
    pub fn calibrate(&mut self, messages: &[Message], actual: usize) {
        if actual > 0 {
            self.scale = (actual as f64 / self.raw(messages)).clamp(0.6, 2.5);
        }
    }
}

fn size(m: &Message) -> usize {
    let calls: usize =
        m.tool_calls.iter().map(|c| c.function.name.len() + c.function.arguments.to_string().len() + 20).sum();
    m.content.len() + calls + 16
}

const CLEARED: &str = "[old output removed to save space; call the tool again if you need it]";

/// How many tool results of the current request have been cleared.
pub fn cleared_now(messages: &[Message]) -> usize {
    let request = messages.iter().rposition(|m| m.role == "user").unwrap_or(0);
    messages[request..].iter().filter(|m| m.role == "tool" && m.content == CLEARED).count()
}

#[derive(Debug, Default, PartialEq)]
pub struct Trimmed {
    pub stubbed: usize,
    pub dropped: usize,
}

impl Trimmed {
    pub fn any(&self) -> bool {
        self.stubbed + self.dropped > 0
    }
}

/// Once `messages` exceed `limit` tokens, shrinks them to `target` where
/// possible. Going well below the limit matters: every trim changes text Ollama
/// has already read, which it must then read again. The system prompt
/// (first message), the current request (last user message) and the newest
/// message always stay as they are.
pub fn trim(messages: &mut Vec<Message>, meter: &Meter, limit: usize, target: usize) -> Trimmed {
    let mut done = Trimmed::default();
    if meter.estimate(messages) <= limit {
        return done;
    }
    let over = |m: &[Message]| meter.estimate(m) > target;

    // Results after the last reply have not been read by the model yet.
    let unseen = messages.iter().rposition(|m| m.role == "assistant").unwrap_or(1);
    for m in 1..unseen {
        if !over(messages) {
            return done;
        }
        done.stubbed += stub(&mut messages[m]);
    }
    // What was said matters more than old tool output, so it goes only when there
    // is no other way to fit. Always whole groups, oldest first: a tool result
    // must not outlive the call that produced it.
    while meter.estimate(messages) > limit {
        let current = messages.iter().rposition(|m| m.role == "user").unwrap_or(0);
        let start = if current > 1 { 1 } else { current + 1 };
        let boundary = if current > 1 { "user" } else { "assistant" };
        let next = messages.iter().skip(start + 1).position(|m| m.role == boundary);
        let Some(end) = next.map(|n| start + 1 + n) else { break };
        messages.drain(start..end);
        done.dropped += end - start;
    }
    // Only when nothing else is left, and only as far as needed to fit.
    for i in 1..messages.len().saturating_sub(1) {
        if meter.estimate(messages) <= limit {
            break;
        }
        done.stubbed += stub(&mut messages[i]);
    }
    done
}

/// Shortens a tool result. Returns how many were shortened.
fn stub(m: &mut Message) -> usize {
    if m.role != "tool" || m.content.len() <= 120 {
        return 0;
    }
    m.content = CLEARED.into();
    1
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::message::ToolCall;
    use serde_json::json;

    fn call() -> Message {
        Message::assistant("", vec![ToolCall::new("read_file", json!({"path": "a"}))])
    }
    fn result() -> Message {
        Message::tool("read_file", "x".repeat(3500))
    }
    fn chat() -> Vec<Message> {
        vec![
            Message::system("sys"),
            Message::user("first"),
            call(),
            result(),
            Message::assistant("answer", vec![]),
            Message::user("second"),
            call(),
            result(),
            call(),
            result(),
        ]
    }

    #[test]
    fn leaves_small_conversations_alone() {
        let mut m = chat();
        assert!(!trim(&mut m, &Meter::new(0), 10_000, 10_000).any());
        assert_eq!(m, chat());
    }

    #[test]
    fn stubs_oldest_results_first() {
        let mut m = chat();
        assert_eq!(trim(&mut m, &Meter::new(0), 2_300, 2_300), Trimmed { stubbed: 1, dropped: 0 });
        assert!(m[3].content.contains("removed") && m[7].content.len() == 3500);
    }

    #[test]
    fn then_drops_old_exchanges_but_keeps_the_request() {
        let mut m = chat();
        let t = trim(&mut m, &Meter::new(0), 1_080, 1_080);
        assert_eq!((t.stubbed, t.dropped), (2, 4));
        assert_eq!((m[0].content.as_str(), m[1].content.as_str()), ("sys", "second"));
        trim(&mut m, &Meter::new(0), 1, 1);
        let roles: Vec<_> = m.iter().map(|m| m.role.as_str()).collect();
        assert_eq!(roles, ["system", "user", "assistant", "tool"]);
    }

    #[test]
    fn calibration_follows_real_counts() {
        let mut meter = Meter::new(0);
        let m = [Message::user("x".repeat(3484))];
        assert_eq!(meter.estimate(&m), 1000);
        meter.calibrate(&m, 1500);
        assert_eq!(meter.estimate(&m), 1500);
        meter.calibrate(&m, 0);
        assert_eq!(meter.estimate(&m), 1500);
    }
}
