//! The built-in tools: read, write, edit and bash.
//!
//! Relative paths are resolved against the process's working directory.

mod bash;
mod edit;
mod read;
mod write;

pub use bash::Bash;
pub use edit::Edit;
pub use read::Read;
pub use write::Write;

use crate::tool::Tool;

/// The default tool set.
pub fn default_tools() -> Vec<Box<dyn Tool>> {
    vec![
        Box::new(Read),
        Box::new(Write),
        Box::new(Edit),
        Box::new(Bash),
    ]
}

/// Cuts `text` to at most `max_bytes`, keeping whole characters, and says how much was cut.
fn truncate(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_owned();
    }
    let mut end = max_bytes;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!(
        "{}\n[output truncated: {} of {} bytes shown]",
        &text[..end],
        end,
        text.len()
    )
}

/// Cuts `text` to about `max_bytes` by dropping the middle, keeping the start and the end.
///
/// Command output usually has its most useful part (errors, test summaries) at the end, so
/// keeping only the start would lose it. `note` is added where the middle was cut.
fn truncate_middle(text: &str, max_bytes: usize, note: &str) -> String {
    if text.len() <= max_bytes {
        return text.to_owned();
    }
    let mut head_end = max_bytes / 2;
    while !text.is_char_boundary(head_end) {
        head_end -= 1;
    }
    let mut tail_start = text.len() - (max_bytes - head_end);
    while !text.is_char_boundary(tail_start) {
        tail_start += 1;
    }
    let omitted = tail_start - head_end;
    format!(
        "{}\n[... {omitted} bytes omitted{note} ...]\n{}",
        &text[..head_end],
        &text[tail_start..]
    )
}

/// Returns the value of a string field of a tool's input, for summaries.
fn str_field<'a>(input: &'a serde_json::Value, field: &str) -> &'a str {
    input.get(field).and_then(|v| v.as_str()).unwrap_or("?")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncate_keeps_short_text() {
        assert_eq!(truncate("abc", 10), "abc");
    }

    #[test]
    fn truncate_middle_keeps_head_and_tail() {
        let text = format!("{}{}{}", "a".repeat(10), "b".repeat(100), "c".repeat(10));
        let out = truncate_middle(&text, 20, "; see log");
        assert_eq!(
            out,
            format!(
                "{}\n[... 100 bytes omitted; see log ...]\n{}",
                "a".repeat(10),
                "c".repeat(10)
            )
        );
        assert_eq!(truncate_middle("short", 20, ""), "short");
    }

    #[test]
    fn truncate_respects_char_boundaries() {
        let out = truncate("héllo", 2); // 'é' spans bytes 1..3
        assert!(out.starts_with("h\n[output truncated: 1 of 6 bytes"));
    }
}
