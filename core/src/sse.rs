//! A small Server-Sent Events decoder.
//!
//! Both the Messages API and OpenAI-compatible chat APIs stream their replies as SSE: blocks of `field: value` lines separated by a
//! blank line. Bytes arrive in arbitrary chunks, so the decoder buffers until it has a whole
//! event. See <https://html.spec.whatwg.org/multipage/server-sent-events.html>.

/// One decoded event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SseEvent {
    /// The `event:` field, or `"message"` when the event has none.
    pub event: String,
    /// The `data:` lines, joined with `\n`.
    pub data: String,
}

/// Turns chunks of bytes into [`SseEvent`]s.
#[derive(Debug, Default)]
pub struct SseDecoder {
    /// Bytes received that do not yet end in a newline.
    buffer: Vec<u8>,
    event: Option<String>,
    data: Vec<String>,
}

impl SseDecoder {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feeds a chunk of bytes and returns every event it completed.
    pub fn push(&mut self, chunk: &[u8]) -> Vec<SseEvent> {
        self.buffer.extend_from_slice(chunk);
        let mut events = Vec::new();

        // Handle each complete line. Splitting on b'\n' is safe in UTF-8 because that byte
        // never appears inside a multi-byte character.
        while let Some(newline) = self.buffer.iter().position(|&b| b == b'\n') {
            let mut line: Vec<u8> = self.buffer.drain(..=newline).collect();
            line.pop(); // the '\n'
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            let line = String::from_utf8_lossy(&line);
            if let Some(event) = self.handle_line(&line) {
                events.push(event);
            }
        }
        events
    }

    /// Applies one line. A blank line ends the current event and returns it.
    fn handle_line(&mut self, line: &str) -> Option<SseEvent> {
        if line.is_empty() {
            return self.dispatch();
        }
        if line.starts_with(':') {
            return None; // a comment, used as a keep-alive
        }

        let (field, value) = match line.split_once(':') {
            Some((field, value)) => (field, value.strip_prefix(' ').unwrap_or(value)),
            None => (line, ""),
        };
        match field {
            "event" => self.event = Some(value.to_owned()),
            "data" => self.data.push(value.to_owned()),
            _ => {} // `id`, `retry` and unknown fields are not needed here
        }
        None
    }

    fn dispatch(&mut self) -> Option<SseEvent> {
        let event = self.event.take();
        if self.data.is_empty() {
            return None;
        }
        let data = std::mem::take(&mut self.data).join("\n");
        Some(SseEvent {
            event: event.unwrap_or_else(|| "message".to_owned()),
            data,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(event: &str, data: &str) -> SseEvent {
        SseEvent {
            event: event.into(),
            data: data.into(),
        }
    }

    #[test]
    fn decodes_whole_events() {
        let mut decoder = SseDecoder::new();
        let events = decoder.push(b"event: ping\ndata: {}\n\nevent: a\ndata: 1\n\n");
        assert_eq!(events, vec![event("ping", "{}"), event("a", "1")]);
    }

    #[test]
    fn buffers_events_split_across_chunks() {
        let mut decoder = SseDecoder::new();
        assert!(decoder.push(b"event: a\nda").is_empty());
        assert!(decoder.push(b"ta: hel").is_empty());
        assert_eq!(decoder.push(b"lo\n\n"), vec![event("a", "hello")]);
    }

    #[test]
    fn handles_crlf_comments_and_multiline_data() {
        let mut decoder = SseDecoder::new();
        let events = decoder.push(b": keep-alive\r\ndata: one\r\ndata:two\r\n\r\n");
        assert_eq!(events, vec![event("message", "one\ntwo")]);
    }

    #[test]
    fn keeps_utf8_split_across_chunks() {
        let text = "data: héllo\n\n".as_bytes();
        let split = text.iter().position(|&b| b == 0xC3).unwrap() + 1; // inside 'é'
        let mut decoder = SseDecoder::new();
        assert!(decoder.push(&text[..split]).is_empty());
        assert_eq!(
            decoder.push(&text[split..]),
            vec![event("message", "héllo")]
        );
    }
}
