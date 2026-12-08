//! Forwarding the output of a tool to the stdout and stderr of the current process.

use std::io::{self, IsTerminal as _, Write as _};

/// A stream of the current process.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Console {
    Stdout,
    Stderr,
}

impl Console {
    /// Writes `bytes` and flushes them, so a partial line shows up in the log right away.
    ///
    /// The write blocks while the stream is full.
    pub(crate) fn write(self, bytes: &[u8]) -> io::Result<()> {
        match self {
            Self::Stdout => {
                let mut stdout = io::stdout().lock();
                stdout.write_all(bytes)?;
                stdout.flush()
            }
            Self::Stderr => {
                let mut stderr = io::stderr().lock();
                stderr.write_all(bytes)?;
                stderr.flush()
            }
        }
    }

    fn is_terminal(self) -> bool {
        match self {
            Self::Stdout => io::stdout().is_terminal(),
            Self::Stderr => io::stderr().is_terminal(),
        }
    }
}

/// Forwards one stream of a tool to a [`Console`].
#[derive(Debug)]
pub(crate) struct Forward {
    console: Console,
    decoder: Option<Utf8Decoder>,
}

impl Forward {
    pub(crate) fn new(console: Console) -> Self {
        // A Windows console rejects a write that is not UTF-8, and a character the stdout and
        // stderr of the tool both split would interleave there, so each stream is decoded
        // separately before it is shown.
        let decoder = (cfg!(windows) && console.is_terminal()).then(Utf8Decoder::default);
        Self { console, decoder }
    }

    pub(crate) fn write(&mut self, chunk: &[u8]) -> io::Result<()> {
        match &mut self.decoder {
            Some(decoder) => self.console.write(decoder.decode(chunk).as_bytes()),
            None => self.console.write(chunk),
        }
    }

    /// Writes a character the output ended in the middle of, as `U+FFFD`.
    pub(crate) fn finish(&mut self) -> io::Result<()> {
        if let Some(decoder) = &mut self.decoder {
            let rest = decoder.finish();
            if !rest.is_empty() {
                self.console.write(rest.as_bytes())?;
            }
        }
        Ok(())
    }
}

/// Decodes a stream of bytes as UTF-8, replacing invalid bytes with `U+FFFD`.
#[derive(Debug, Default)]
struct Utf8Decoder {
    /// The start of a character that the last chunk ended in the middle of.
    incomplete: Vec<u8>,
}

impl Utf8Decoder {
    /// Decodes `chunk`, holding back a character it ends in the middle of until the next chunk.
    fn decode(&mut self, chunk: &[u8]) -> String {
        self.incomplete.extend_from_slice(chunk);
        let rest = self.incomplete.split_off(complete_len(&self.incomplete));
        let text = String::from_utf8_lossy(&self.incomplete).into_owned();
        self.incomplete = rest;
        text
    }

    fn finish(&mut self) -> String {
        let text = String::from_utf8_lossy(&self.incomplete).into_owned();
        self.incomplete.clear();
        text
    }
}

/// The length of `bytes` without a character its end cuts off, which the next chunk may complete.
fn complete_len(bytes: &[u8]) -> usize {
    let mut start = 0;
    while let Some(rest) = bytes.get(start..) {
        let Err(err) = std::str::from_utf8(rest) else {
            break;
        };
        match err.error_len() {
            // Invalid bytes, which decoding replaces, so the rest is checked after them.
            Some(invalid_len) => start += err.valid_up_to() + invalid_len,
            None => return start + err.valid_up_to(),
        }
    }
    bytes.len()
}

#[cfg(test)]
mod tests {
    use super::Utf8Decoder;

    fn decode(chunks: &[&[u8]]) -> Vec<String> {
        let mut decoder = Utf8Decoder::default();
        let mut texts: Vec<String> = chunks.iter().map(|chunk| decoder.decode(chunk)).collect();
        texts.push(decoder.finish());
        texts
    }

    #[test]
    fn passes_complete_text_through() {
        assert_eq!(
            decode(&[b"one", "zwei \u{00E9}".as_bytes()]),
            ["one", "zwei \u{00E9}", ""]
        );
    }

    #[test]
    fn holds_back_a_character_split_across_chunks() {
        // "€" is the three bytes 0xE2 0x82 0xAC.
        assert_eq!(decode(&[b"a\xE2\x82", b"\xACb"]), ["a", "\u{20AC}b", ""]);
    }

    #[test]
    fn replaces_invalid_bytes_right_away() {
        assert_eq!(
            decode(&[b"a\xFFb", b"\x80c"]),
            ["a\u{FFFD}b", "\u{FFFD}c", ""]
        );
    }

    #[test]
    fn replaces_a_byte_that_never_starts_a_character_right_away() {
        // 0xC0 would start a two-byte character, but every such character has a shorter form.
        assert_eq!(decode(&[b"a\xC0", b"b"]), ["a\u{FFFD}", "b", ""]);
    }

    #[test]
    fn replaces_a_character_the_output_ends_in() {
        assert_eq!(decode(&[b"a\xF0\x9F"]), ["a", "\u{FFFD}"]);
    }
}
