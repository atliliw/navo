//! Incremental Server-Sent Events parser.
//!
//! Bytes are buffered per line so multibyte UTF-8 characters split across
//! network chunks are decoded only after the complete line arrives. Each
//! complete event is emitted when a blank line ends it; a final event without
//! a trailing blank line is emitted at end of stream.

use anyhow::{anyhow, bail, Result};

use super::MAX_SSE_LINE_BYTES;

/// One dispatched SSE event.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct SseEvent {
    pub event: Option<String>,
    pub data: String,
}

/// Line-buffered SSE parser fed with arbitrary byte chunks.
pub(super) struct SseParser {
    line: Vec<u8>,
    event: Option<String>,
    data: Option<String>,
}

impl SseParser {
    pub(super) fn new() -> Self {
        Self {
            line: Vec::new(),
            event: None,
            data: None,
        }
    }

    /// Feed a raw network chunk and receive any events that became complete.
    pub(super) fn feed(&mut self, mut chunk: &[u8], out: &mut Vec<SseEvent>) -> Result<()> {
        while let Some(pos) = chunk.iter().position(|&byte| byte == b'\n') {
            self.line.extend_from_slice(&chunk[..pos]);
            chunk = &chunk[pos + 1..];
            self.process_line(out)?;
        }
        self.line.extend_from_slice(chunk);
        if self.line.len() > MAX_SSE_LINE_BYTES {
            bail!("Provider stream event exceeded the maximum size");
        }
        Ok(())
    }

    /// Flush a trailing line and pending event when the stream closes.
    pub(super) fn finish(&mut self, out: &mut Vec<SseEvent>) -> Result<()> {
        if !self.line.is_empty() {
            self.process_line(out)?;
        }
        self.dispatch(out);
        Ok(())
    }

    fn process_line(&mut self, out: &mut Vec<SseEvent>) -> Result<()> {
        let mut bytes = std::mem::take(&mut self.line);
        if bytes.len() > MAX_SSE_LINE_BYTES {
            bail!("Provider stream event exceeded the maximum size");
        }
        if bytes.last() == Some(&b'\r') {
            bytes.pop();
        }
        let line = std::str::from_utf8(&bytes)
            .map_err(|_| anyhow!("Provider stream contained invalid UTF-8"))?;
        if line.is_empty() {
            self.dispatch(out);
            return Ok(());
        }
        // Lines starting with ':' are SSE comments such as keep-alives.
        if line.starts_with(':') {
            return Ok(());
        }
        let (field, mut value) = match line.find(':') {
            Some(pos) => (&line[..pos], &line[pos + 1..]),
            None => (line, ""),
        };
        if let Some(stripped) = value.strip_prefix(' ') {
            value = stripped;
        }
        match field {
            "event" => self.event = Some(value.to_string()),
            "data" => match &mut self.data {
                Some(existing) => {
                    existing.push('\n');
                    existing.push_str(value);
                }
                None => self.data = Some(value.to_string()),
            },
            // `id` and `retry` are not used for one-shot requests.
            _ => {}
        }
        Ok(())
    }

    fn dispatch(&mut self, out: &mut Vec<SseEvent>) {
        if let Some(data) = self.data.take() {
            out.push(SseEvent {
                event: self.event.take(),
                data,
            });
        } else {
            self.event = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_events_across_arbitrary_chunks_and_crlf() {
        let mut parser = SseParser::new();
        let mut events = Vec::new();
        let payload = b"event: delta\r\ndata: {\"text\":\"caf\xc3\xa9\"}\r\n\r\n: keep-alive\n\ndata: two\ndata: lines\n\n";
        // Split inside the two-byte UTF-8 sequence to verify line buffering.
        for chunk in payload.chunks(7) {
            parser.feed(chunk, &mut events).unwrap();
        }
        parser.finish(&mut events).unwrap();
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].event.as_deref(), Some("delta"));
        assert_eq!(events[0].data, "{\"text\":\"café\"}");
        assert_eq!(events[1].event, None);
        assert_eq!(events[1].data, "two\nlines");
    }

    #[test]
    fn flushes_a_final_event_without_trailing_blank_line() {
        let mut parser = SseParser::new();
        let mut events = Vec::new();
        parser.feed(b"data: last", &mut events).unwrap();
        assert!(events.is_empty());
        parser.finish(&mut events).unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].data, "last");
    }

    #[test]
    fn rejects_invalid_utf8_and_oversized_lines() {
        let mut parser = SseParser::new();
        let mut events = Vec::new();
        assert!(parser.feed(b"data: \xff\n", &mut events).is_err());

        let mut parser = SseParser::new();
        let huge = vec![b'a'; MAX_SSE_LINE_BYTES + 1];
        assert!(parser.feed(&huge, &mut events).is_err());
    }
}
