//! Incremental Server-Sent Events parser (WHATWG `text/event-stream`).
//!
//! Bytes arrive in arbitrary chunks; the parser buffers until a line ends (LF, CRLF or a
//! lone CR, even when the CR and LF land in different chunks), so multi-byte UTF-8
//! sequences and events split across reads are reassembled correctly.

/// Longest line we buffer before giving up (protects against a server that never sends `\n`).
const MAX_LINE: usize = 8 * 1024 * 1024;

/// One dispatched event.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct SseEvent {
    /// The `event:` field, if any (`None` means the default "message" type).
    pub event: Option<String>,
    /// All `data:` lines joined with `\n`.
    pub data: String,
}

#[derive(Default)]
pub(crate) struct SseParser {
    line: Vec<u8>,
    /// The previous chunk ended in `\r`; a leading `\n` in the next chunk belongs to it.
    after_cr: bool,
    started: bool,
    event: Option<String>,
    data: String,
    has_data: bool,
}

impl SseParser {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feeds a chunk, appending any completed events to `out`.
    pub fn feed(&mut self, chunk: &[u8], out: &mut Vec<SseEvent>) -> Result<(), String> {
        let mut rest = chunk;
        if self.after_cr {
            self.after_cr = false;
            if let Some(stripped) = rest.strip_prefix(b"\n") {
                rest = stripped;
            }
        }
        while let Some(pos) = rest.iter().position(|&b| b == b'\n' || b == b'\r') {
            self.line.extend_from_slice(&rest[..pos]);
            self.end_line(out);
            if rest[pos] == b'\r' {
                match rest.get(pos + 1) {
                    Some(b'\n') => rest = &rest[pos + 2..],
                    Some(_) => rest = &rest[pos + 1..],
                    None => {
                        self.after_cr = true;
                        rest = &[];
                    }
                }
            } else {
                rest = &rest[pos + 1..];
            }
        }
        self.line.extend_from_slice(rest);
        if self.line.len() > MAX_LINE {
            return Err("The provider sent an oversized stream line.".into());
        }
        Ok(())
    }

    /// End of stream: processes an unterminated last line and dispatches a pending event.
    /// (Lenient: some servers close right after the last `data:` line without a blank line.)
    pub fn finish(&mut self, out: &mut Vec<SseEvent>) {
        if !self.line.is_empty() {
            self.end_line(out);
        }
        self.dispatch(out);
    }

    fn end_line(&mut self, out: &mut Vec<SseEvent>) {
        let mut bytes = std::mem::take(&mut self.line);
        if !self.started {
            self.started = true;
            if bytes.starts_with(b"\xEF\xBB\xBF") {
                bytes.drain(..3);
            }
        }
        if bytes.is_empty() {
            self.dispatch(out);
            return;
        }
        if bytes[0] == b':' {
            return; // comment / keep-alive
        }
        let line = String::from_utf8_lossy(&bytes);
        let (field, value) = match line.split_once(':') {
            Some((f, v)) => (f, v.strip_prefix(' ').unwrap_or(v)),
            None => (line.as_ref(), ""),
        };
        match field {
            "event" => self.event = Some(value.to_owned()),
            "data" => {
                if self.has_data {
                    self.data.push('\n');
                }
                self.data.push_str(value);
                self.has_data = true;
            }
            _ => {} // id, retry and unknown fields don't matter here
        }
    }

    fn dispatch(&mut self, out: &mut Vec<SseEvent>) {
        let event = self.event.take();
        if self.has_data {
            self.has_data = false;
            out.push(SseEvent { event: event.filter(|e| !e.is_empty()), data: std::mem::take(&mut self.data) });
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Parses `bytes` fed in chunks of the given sizes (cycled).
    pub(crate) fn parse_chunked(bytes: &[u8], sizes: &[usize]) -> Vec<SseEvent> {
        let mut p = SseParser::new();
        let mut out = Vec::new();
        let mut i = 0;
        let mut k = 0;
        while i < bytes.len() {
            let n = sizes[k % sizes.len()].max(1).min(bytes.len() - i);
            p.feed(&bytes[i..i + n], &mut out).unwrap();
            i += n;
            k += 1;
        }
        p.finish(&mut out);
        out
    }

    fn ev(event: Option<&str>, data: &str) -> SseEvent {
        SseEvent { event: event.map(str::to_owned), data: data.to_owned() }
    }

    #[test]
    fn basic_events_comments_and_fields() {
        let s = b": hello\nevent: a\ndata: one\nid: 7\nretry: 100\n\ndata:two\ndata:  three\n\n:ping\n\n";
        assert_eq!(parse_chunked(s, &[usize::MAX]), vec![ev(Some("a"), "one"), ev(None, "two\n three")]);
    }

    #[test]
    fn line_endings_crlf_cr_lf_mixed() {
        let expected = vec![ev(Some("x"), "1"), ev(None, "2")];
        for s in [
            &b"event: x\r\ndata: 1\r\n\r\ndata: 2\r\n\r\n"[..],
            &b"event: x\rdata: 1\r\rdata: 2\r\r"[..],
            &b"event: x\ndata: 1\r\n\ndata: 2\r\r\n"[..],
        ] {
            for size in 1..=s.len() {
                assert_eq!(
                    parse_chunked(s, &[size]),
                    expected,
                    "chunk size {size} for {:?}",
                    String::from_utf8_lossy(s)
                );
            }
        }
    }

    #[test]
    fn crlf_split_between_chunks_is_one_line_break() {
        let mut p = SseParser::new();
        let mut out = Vec::new();
        p.feed(b"data: a\r", &mut out).unwrap();
        p.feed(b"\n\r", &mut out).unwrap();
        p.feed(b"\n", &mut out).unwrap();
        assert_eq!(out, vec![ev(None, "a")]);
    }

    #[test]
    fn utf8_split_across_chunks() {
        let s = "data: héllo — 世界 🎉\n\n".as_bytes();
        for size in 1..=s.len() {
            assert_eq!(parse_chunked(s, &[size]), vec![ev(None, "héllo — 世界 🎉")]);
        }
    }

    #[test]
    fn bom_empty_data_and_unterminated_tail() {
        let s = b"\xEF\xBB\xBFdata: first\n\nevent: lonely\n\ndata:\n\ndata: [DONE]";
        assert_eq!(parse_chunked(s, &[3]), vec![ev(None, "first"), ev(None, ""), ev(None, "[DONE]")]);
    }

    #[test]
    fn field_without_colon_and_empty_event_name() {
        let s = b"data\n\nevent:\ndata: x\n\n";
        assert_eq!(parse_chunked(s, &[2]), vec![ev(None, ""), ev(None, "x")]);
    }

    #[test]
    fn oversized_line_is_an_error() {
        let mut p = SseParser::new();
        let mut out = Vec::new();
        let big = vec![b'a'; MAX_LINE + 1];
        assert!(p.feed(&big, &mut out).is_err());
    }
}
