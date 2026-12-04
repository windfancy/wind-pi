//! Shared SSE line reading for streaming providers.

use std::time::Duration;

use anyhow::{Context, Result, bail};
use futures_util::StreamExt;

/// Reads a response as UTF-8 lines (split on LF, trailing CR stripped),
/// calling `on_line` for each. Stops when the stream ends or `on_line`
/// returns false. A stream that produces no bytes for `idle` is an error.
pub async fn read_lines(
    response: reqwest::Response,
    idle: Duration,
    mut on_line: impl FnMut(&str) -> bool,
) -> Result<()> {
    let mut stream = response.bytes_stream();
    // Keep raw bytes: a UTF-8 character may be split across two network
    // chunks, and decoding each chunk separately would replace it with U+FFFD.
    let mut buffer: Vec<u8> = Vec::new();
    loop {
        let next = match tokio::time::timeout(idle, stream.next()).await {
            Ok(next) => next,
            Err(_) => bail!("the model stream stalled for {}s", idle.as_secs()),
        };
        let Some(chunk) = next else {
            break;
        };
        let chunk = chunk.context("failed while reading the response stream")?;
        buffer.extend_from_slice(&chunk);
        while let Some(newline) = buffer.iter().position(|byte| *byte == b'\n') {
            let line: Vec<u8> = buffer.drain(..=newline).collect();
            let line = String::from_utf8_lossy(&line[..line.len() - 1]);
            if !on_line(line.trim_end_matches('\r')) {
                return Ok(());
            }
        }
    }
    // Some servers omit the trailing newline on the last event.
    if !buffer.is_empty() {
        let line = String::from_utf8_lossy(&buffer);
        on_line(line.trim_end_matches('\r'));
    }
    Ok(())
}

/// Reads a response as raw chunks, calling `on_chunk` for each. Stops when the
/// stream ends or `on_chunk` returns false; a silent stream is an error.
pub async fn read_chunks(
    response: reqwest::Response,
    idle: Duration,
    mut on_chunk: impl FnMut(&[u8]) -> bool,
) -> Result<()> {
    let mut stream = response.bytes_stream();
    loop {
        let next = match tokio::time::timeout(idle, stream.next()).await {
            Ok(next) => next,
            Err(_) => bail!("the model stream stalled for {}s", idle.as_secs()),
        };
        let Some(chunk) = next else {
            break;
        };
        let chunk = chunk.context("failed while reading the response stream")?;
        if !on_chunk(&chunk) {
            return Ok(());
        }
    }
    Ok(())
}
