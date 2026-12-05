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
    fn truncate_respects_char_boundaries() {
        let out = truncate("héllo", 2); // 'é' spans bytes 1..3
        assert!(out.starts_with("h\n[output truncated: 1 of 6 bytes"));
    }
}
