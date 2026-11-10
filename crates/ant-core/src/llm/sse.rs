//! Minimal incremental Server-Sent Events parser.
//!
//! Bytes are buffered until a full line is available, so multi-byte UTF-8
//! characters split across network chunks are handled correctly.

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SseEvent {
    pub event: Option<String>,
    pub data: String,
}

#[derive(Debug, Default)]
pub(crate) struct SseParser {
    buf: Vec<u8>,
    event: Option<String>,
    data: String,
}

impl SseParser {
    /// Feeds a chunk and returns every event it completed.
    pub fn push(&mut self, chunk: &[u8]) -> Vec<SseEvent> {
        self.buf.extend_from_slice(chunk);
        let mut out = Vec::new();
        while let Some(pos) = self.buf.iter().position(|&b| b == b'\n') {
            let mut line: Vec<u8> = self.buf.drain(..=pos).collect();
            line.pop();
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            let line = String::from_utf8_lossy(&line);
            self.handle_line(&line, &mut out);
        }
        out
    }

    /// Flushes an event left unterminated at end of stream.
    pub fn finish(&mut self) -> Option<SseEvent> {
        let mut out = Vec::new();
        if !self.buf.is_empty() {
            let rest = std::mem::take(&mut self.buf);
            let line = String::from_utf8_lossy(&rest).into_owned();
            self.handle_line(line.trim_end_matches('\r'), &mut out);
        }
        self.handle_line("", &mut out);
        out.pop()
    }

    fn handle_line(&mut self, line: &str, out: &mut Vec<SseEvent>) {
        if line.is_empty() {
            if !self.data.is_empty() || self.event.is_some() {
                out.push(SseEvent {
                    event: self.event.take(),
                    data: std::mem::take(&mut self.data),
                });
            }
            return;
        }
        if line.starts_with(':') {
            return; // comment / keep-alive
        }
        let (field, value) = match line.split_once(':') {
            Some((f, v)) => (f, v.strip_prefix(' ').unwrap_or(v)),
            None => (line, ""),
        };
        match field {
            "event" => self.event = Some(value.to_owned()),
            "data" => {
                if !self.data.is_empty() {
                    self.data.push('\n');
                }
                self.data.push_str(value);
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_events_split_across_chunks() {
        let mut p = SseParser::default();
        assert!(p.push(b"event: ping\nda").is_empty());
        let events = p.push(b"ta: {\"a\":1}\n\n");
        assert_eq!(
            events,
            vec![SseEvent {
                event: Some("ping".into()),
                data: "{\"a\":1}".into()
            }]
        );
    }

    #[test]
    fn handles_crlf_and_comments() {
        let mut p = SseParser::default();
        let events = p.push(b": keepalive\r\ndata: x\r\n\r\ndata: y\r\n\r\n");
        let data: Vec<_> = events.into_iter().map(|e| e.data).collect();
        assert_eq!(data, ["x", "y"]);
    }

    #[test]
    fn keeps_utf8_split_across_chunks() {
        let text = "data: สวัสดี\n\n".as_bytes();
        let mut p = SseParser::default();
        assert!(p.push(&text[..8]).is_empty());
        let events = p.push(&text[8..]);
        assert_eq!(events[0].data, "สวัสดี");
    }

    #[test]
    fn finish_flushes_trailing_event() {
        let mut p = SseParser::default();
        assert!(p.push(b"data: tail").is_empty());
        assert_eq!(p.finish().map(|e| e.data).as_deref(), Some("tail"));
    }
}
