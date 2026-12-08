//! Splitting the output of a tool into lines as it arrives in chunks.

/// The start of a line whose end has not arrived yet.
#[derive(Debug, Default)]
pub(crate) struct LineBuffer {
    pending: Vec<u8>,
}

impl LineBuffer {
    /// Passes each line that `chunk` completes to `on_line`, and keeps the rest for later chunks.
    pub(crate) fn push(&mut self, chunk: &[u8], mut on_line: impl FnMut(&str)) {
        let mut segments = chunk.split(|&byte| byte == b'\n').peekable();
        while let Some(segment) = segments.next() {
            self.pending.extend_from_slice(segment);
            // Every segment but the last one ended at a `\n`.
            if segments.peek().is_some() {
                let line = self.pending.strip_suffix(b"\r").unwrap_or(&self.pending);
                emit(line, &mut on_line);
                self.pending.clear();
            }
        }
    }

    /// Passes the last line to `on_line` as it is, if the output did not end with a `\n`.
    pub(crate) fn finish(&mut self, mut on_line: impl FnMut(&str)) {
        if !self.pending.is_empty() {
            emit(&self.pending, &mut on_line);
            self.pending.clear();
        }
    }
}

/// Decodes a whole line, so a UTF-8 character split across chunks stays intact.
fn emit(line: &[u8], on_line: &mut impl FnMut(&str)) {
    on_line(&String::from_utf8_lossy(line));
}

#[cfg(test)]
mod tests {
    use super::LineBuffer;

    fn split(chunks: &[&[u8]]) -> Vec<String> {
        let mut lines = Vec::new();
        let mut buffer = LineBuffer::default();
        for chunk in chunks {
            buffer.push(chunk, |line| lines.push(line.to_owned()));
        }
        buffer.finish(|line| lines.push(line.to_owned()));
        lines
    }

    #[test]
    fn splits_lines_within_a_chunk() {
        assert_eq!(split(&[b"one\ntwo\n"]), ["one", "two"]);
    }

    #[test]
    fn joins_lines_across_chunks() {
        assert_eq!(split(&[b"o", b"ne\ntw", b"o\n"]), ["one", "two"]);
    }

    #[test]
    fn strips_carriage_returns_split_from_their_newline() {
        assert_eq!(split(&[b"one\r", b"\ntwo\r\n"]), ["one", "two"]);
    }

    #[test]
    fn keeps_carriage_returns_inside_a_line() {
        assert_eq!(split(&[b"one\rtwo\n"]), ["one\rtwo"]);
    }

    #[test]
    fn keeps_empty_lines() {
        assert_eq!(split(&[b"\n\none\n"]), ["", "", "one"]);
    }

    #[test]
    fn passes_the_last_line_without_a_line_ending() {
        assert_eq!(split(&[b"one\ntw", b"o"]), ["one", "two"]);
    }

    #[test]
    fn keeps_a_carriage_return_without_a_newline() {
        assert_eq!(split(&[b"one\r\nprogress\r"]), ["one", "progress\r"]);
    }

    #[test]
    fn decodes_characters_split_across_chunks() {
        // "é" is the two bytes 0xC3 0xA9.
        assert_eq!(split(&[b"\xC3", b"\xA9\n"]), ["é"]);
    }

    #[test]
    fn replaces_invalid_utf8() {
        assert_eq!(split(&[b"a\xFFb\n"]), ["a\u{FFFD}b"]);
    }
}
