//! Writing the input of a running tool and reading its output.

use crate::Listeners;
use crate::console::{Console, Forward};
use crate::lines::LineBuffer;
use std::io;
use std::process::ExitStatus;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWriteExt as _};
use tokio::process::{Child, ChildStdin};

/// Where the output on one stream of the tool goes.
pub(crate) struct Sink<'a> {
    listeners: Listeners<'a>,
    forward: Option<Forward>,
    lines: LineBuffer,
    received: bool,
}

impl<'a> Sink<'a> {
    /// Passes output to `listeners`, and forwards it to `console` unless it is `None`.
    pub(crate) fn new(listeners: Listeners<'a>, console: Option<Console>) -> Self {
        Self {
            listeners,
            forward: console.map(Forward::new),
            lines: LineBuffer::default(),
            received: false,
        }
    }

    /// Whether the tool wrote anything to this stream.
    pub(crate) fn received(&self) -> bool {
        self.received
    }

    async fn write(&mut self, chunk: &[u8]) -> io::Result<()> {
        self.received = true;
        if let Some(on_chunk) = &mut self.listeners.on_chunk {
            on_chunk(chunk);
        }
        if let Some(on_line) = &mut self.listeners.on_line {
            self.lines.push(chunk, on_line);
        }
        if let Some(forward) = &mut self.forward {
            forward.write(chunk).await?;
        }
        Ok(())
    }

    /// Passes on what is left of the output once no more arrives.
    async fn finish(&mut self) -> io::Result<()> {
        if let Some(on_line) = &mut self.listeners.on_line {
            self.lines.finish(on_line);
        }
        if let Some(forward) = &mut self.forward {
            forward.finish().await?;
        }
        Ok(())
    }
}

/// Writes the input of `child` and reads its output until it exits and its streams close.
///
/// Streams still open `stream_close_timeout` after the exit are no longer read.
pub(crate) async fn communicate(
    child: &mut Child,
    input: Option<Vec<u8>>,
    stdout: &mut Sink<'_>,
    stderr: &mut Sink<'_>,
    stream_close_timeout: Duration,
) -> io::Result<ExitStatus> {
    let stdin = child.stdin.take();
    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    // The streams are dropped at the end of this block, which ends their borrow of the sinks.
    let status = {
        // Input and both outputs are transferred concurrently, since a tool can block writing
        // output before it reads its input.
        let mut streams = std::pin::pin!(async {
            tokio::try_join!(
                write_input(stdin, input),
                drain(stdout_pipe, &mut *stdout),
                drain(stderr_pipe, &mut *stderr),
            )
        });

        let exited = tokio::select! {
            status = child.wait() => Some(status?),
            streams = &mut streams => {
                streams?;
                None
            }
        };
        match exited {
            Some(status) => {
                // Streams still open after the timeout are held by a process the tool started,
                // and what it writes later is not part of the output.
                let streams = tokio::time::timeout(stream_close_timeout, &mut streams).await;
                if let Ok(streams) = streams {
                    streams?;
                }
                status
            }
            None => child.wait().await?,
        }
    };
    stdout.finish().await?;
    stderr.finish().await?;
    Ok(status)
}

async fn write_input(stdin: Option<ChildStdin>, input: Option<Vec<u8>>) -> io::Result<()> {
    let (Some(mut stdin), Some(input)) = (stdin, input) else {
        return Ok(());
    };
    // Flushing waits for the last write, which Tokio may still be doing in the background.
    let written = async {
        stdin.write_all(&input).await?;
        stdin.flush().await
    };
    match written.await {
        // The tool closed its stdin, or exited, before reading all of the input.
        Err(err) if err.kind() == io::ErrorKind::BrokenPipe => Ok(()),
        result => result,
    }
}

async fn drain(pipe: Option<impl AsyncRead + Unpin>, sink: &mut Sink<'_>) -> io::Result<()> {
    let Some(mut pipe) = pipe else {
        return Ok(());
    };
    let mut chunk = Vec::with_capacity(8 * 1024);
    loop {
        chunk.clear();
        if pipe.read_buf(&mut chunk).await? == 0 {
            return Ok(());
        }
        sink.write(&chunk).await?;
    }
}
