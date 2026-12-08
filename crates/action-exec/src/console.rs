//! Forwarding the output of a tool to the stdout and stderr of the current process.

use std::io::{self, IsTerminal as _};
use tokio::io::AsyncWriteExt as _;

/// A stream of the current process.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Console {
    Stdout,
    Stderr,
}

impl Console {
    /// Writes `bytes` and flushes them, so a partial line shows up in the log right away.
    ///
    /// Tokio writes on a blocking thread, so a log reader that falls behind only delays this
    /// write, not the other streams of the tool.
    pub(crate) async fn write(self, bytes: &[u8]) -> io::Result<()> {
        match self {
            Self::Stdout => {
                let mut stdout = tokio::io::stdout();
                stdout.write_all(bytes).await?;
                stdout.flush().await
            }
            Self::Stderr => {
                let mut stderr = tokio::io::stderr();
                stderr.write_all(bytes).await?;
                stderr.flush().await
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

    pub(crate) async fn write(&mut self, chunk: &[u8]) -> io::Result<()> {
        match &mut self.decoder {
            Some(decoder) => self.console.write(decoder.decode(chunk).as_bytes()).await,
            None => self.console.write(chunk).await,
        }
    }

    /// Writes a character the output ended in the middle of, as `U+FFFD`.
    pub(crate) async fn finish(&mut self) -> io::Result<()> {
        if let Some(decoder) = &mut self.decoder {
            let rest = decoder.finish();
            if !rest.is_empty() {
                self.console.write(rest.as_bytes()).await?;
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

/// The length of `bytes` without a UTF-8 character cut off at its end.
fn complete_len(bytes: &[u8]) -> usize {
    let len = bytes.len();
    // A character is at most 4 bytes, so a cut off one starts within the last 3.
    for back in 1..=len.min(3) {
        let Some(&byte) = bytes.get(len - back) else {
            break;
        };
        let char_len = match byte {
            // A continuation byte, so the character starts further back.
            0x80..=0xBF => continue,
            0xC0..=0xDF => 2,
            0xE0..=0xEF => 3,
            0xF0..=0xF7 => 4,
            _ => 1,
        };
        return if back < char_len { len - back } else { len };
    }
    len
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
    fn replaces_a_character_the_output_ends_in() {
        assert_eq!(decode(&[b"a\xF0\x9F"]), ["a", "\u{FFFD}"]);
    }
}
