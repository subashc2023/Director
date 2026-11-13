//! Server-sent events as the model APIs stream them: lines of `field: value`, each event ending at
//! a blank line (the WHATWG `text/event-stream` format). Only `event` and `data` are kept; comment
//! lines (`:` first, such as OpenRouter's keepalives) and other fields are skipped. Bytes arrive in
//! arbitrary chunks, so a line split across chunks, or a character split across them, waits for
//! the rest: only whole lines are decoded, and a line break is never inside a UTF-8 sequence.

/// One event: its `event` field, if it had one, and its `data` lines joined by `\n`.
#[derive(Debug, PartialEq)]
pub struct Event {
    pub event: Option<String>,
    pub data: String,
}

#[derive(Default)]
pub struct Parser {
    /// The current line, until its line break arrives.
    line: Vec<u8>,
    event: Option<String>,
    data: Option<String>,
}

impl Parser {
    /// The events `chunk` completes, in order. The error says why the stream isn't one.
    pub fn feed(&mut self, chunk: &[u8]) -> Result<Vec<Event>, String> {
        let mut events = Vec::new();
        let mut rest = chunk;
        while let Some(end) = rest.iter().position(|&b| b == b'\n') {
            self.line.extend_from_slice(&rest[..end]);
            rest = &rest[end + 1..];
            let mut line = std::mem::take(&mut self.line);
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            if let Some(event) = self.take_line(&line)? {
                events.push(event);
            }
        }
        self.line.extend_from_slice(rest);
        Ok(events)
    }

    /// The last event, when the stream ended without the blank line after it.
    pub fn finish(mut self) -> Result<Option<Event>, String> {
        let line = std::mem::take(&mut self.line);
        if !line.is_empty() {
            self.take_line(&line)?;
        }
        Ok(self.dispatch())
    }

    fn take_line(&mut self, line: &[u8]) -> Result<Option<Event>, String> {
        if line.is_empty() {
            return Ok(self.dispatch());
        }
        let line = std::str::from_utf8(line).map_err(|_| "a stream line isn't UTF-8".to_owned())?;
        if line.starts_with(':') {
            return Ok(None);
        }
        let (field, value) = match line.split_once(':') {
            Some((field, value)) => (field, value.strip_prefix(' ').unwrap_or(value)),
            None => (line, ""),
        };
        match field {
            "event" => self.event = Some(value.to_owned()),
            "data" => match &mut self.data {
                Some(data) => {
                    data.push('\n');
                    data.push_str(value);
                }
                None => self.data = Some(value.to_owned()),
            },
            _ => {}
        }
        Ok(None)
    }

    /// The event the lines so far make, if they had data; an event without data is dropped, as
    /// the format says.
    fn dispatch(&mut self) -> Option<Event> {
        let event = self.event.take();
        self.data.take().map(|data| Event { event, data })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(name: Option<&str>, data: &str) -> Event {
        Event {
            event: name.map(str::to_owned),
            data: data.to_owned(),
        }
    }

    /// Feeds `stream` in chunks of `size` bytes, so every split point gets exercised.
    fn parse_in_chunks(stream: &[u8], size: usize) -> Vec<Event> {
        let mut parser = Parser::default();
        let mut events = Vec::new();
        for chunk in stream.chunks(size) {
            events.extend(parser.feed(chunk).unwrap());
        }
        events.extend(parser.finish().unwrap());
        events
    }

    #[test]
    fn events_come_out_whole_however_the_bytes_are_split() {
        let stream = ": OPENROUTER PROCESSING\n\n\
                      data: {\"a\":\"é😀\"}\n\n\
                      event: message_start\r\ndata: one\r\ndata:two\r\n\r\n\
                      id: 7\nretry: 10\ndata: [DONE]\n\n";
        let expected = vec![
            event(None, "{\"a\":\"é😀\"}"),
            event(Some("message_start"), "one\ntwo"),
            event(None, "[DONE]"),
        ];
        for size in 1..=stream.len() {
            assert_eq!(parse_in_chunks(stream.as_bytes(), size), expected, "{size}");
        }
    }

    #[test]
    fn a_last_event_without_its_blank_line_still_counts_and_one_without_data_does_not() {
        assert_eq!(
            parse_in_chunks(b"data: x\ndata: y", 3),
            [event(None, "x\ny")]
        );
        assert_eq!(parse_in_chunks(b"event: ping\n\nevent: ping", 4), []);
        assert_eq!(parse_in_chunks(b"data\n\n", 2), [event(None, "")]);
    }

    #[test]
    fn a_line_that_isnt_utf8_is_refused() {
        let mut parser = Parser::default();
        assert!(parser.feed(b"data: \xff\xfe\n").is_err());
    }
}
