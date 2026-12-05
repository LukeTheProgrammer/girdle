//! Cleaning text before it is drawn.
//!
//! Tool output and model replies can contain terminal escape codes (colours, cursor moves),
//! carriage-return progress bars and other control characters. Drawn as-is, they break
//! Ratatui's width calculations or move the real terminal's cursor. [`sanitize`] keeps only
//! printable text, newlines and spaces.

use std::iter::Peekable;
use std::str::Chars;

/// Spaces a tab is drawn as.
const TAB: &str = "    ";

/// Removes escape sequences and control characters, and resolves carriage returns.
pub fn sanitize(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();

    while let Some(c) = chars.next() {
        match c {
            '\x1b' => skip_escape(&mut chars),
            '\n' => out.push('\n'),
            '\t' => out.push_str(TAB),
            '\r' if chars.peek() == Some(&'\n') => {} // a Windows line ending
            '\r' => {
                // A carriage return redraws the line, as progress bars do: keep what comes
                // after it by dropping the line written so far.
                let line_start = out.rfind('\n').map_or(0, |i| i + 1);
                out.truncate(line_start);
            }
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

/// Skips the rest of an escape sequence; the ESC itself was already read.
fn skip_escape(chars: &mut Peekable<Chars>) {
    match chars.next() {
        // CSI, such as colours (`ESC [ 31 m`): runs until a final byte from '@' to '~'.
        Some('[') => {
            for c in chars.by_ref() {
                if ('@'..='~').contains(&c) {
                    break;
                }
            }
        }
        // OSC (window titles, links) and similar strings: run until BEL or `ESC \`.
        Some(']' | 'P' | 'X' | '^' | '_') => {
            while let Some(c) = chars.next() {
                if c == '\x07' {
                    break;
                }
                if c == '\x1b' {
                    if chars.peek() == Some(&'\\') {
                        chars.next();
                    }
                    break;
                }
            }
        }
        // Other escapes are two characters long, such as `ESC c`.
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_colours_and_cursor_moves() {
        assert_eq!(sanitize("\x1b[1;31merror\x1b[0m: bad\x1b[2K"), "error: bad");
    }

    #[test]
    fn strips_osc_sequences() {
        let link = "\x1b]8;;https://example.com\x07link\x1b]8;;\x1b\\ text";
        assert_eq!(sanitize(link), "link text");
    }

    #[test]
    fn carriage_return_keeps_the_last_redraw() {
        assert_eq!(
            sanitize("start\n 10%\r 50%\r100%\ndone"),
            "start\n100%\ndone"
        );
        assert_eq!(sanitize("a\r\nb"), "a\nb");
    }

    #[test]
    fn drops_other_controls_and_expands_tabs() {
        assert_eq!(sanitize("a\x07b\x08c\td\u{9b}e"), "abc    de");
    }
}
