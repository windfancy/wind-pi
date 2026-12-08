//! The built-in one-shot channels: text, json and rpc.
//!
//! A channel is where an agent event leaves the process. The three CLI modes
//! differ only in framing: text writes deltas as they arrive, json and rpc
//! write one line per event. The TUI has its own channel (the event loop), so
//! this module is the non-interactive half of the `channel` face.

use std::io::Write;
use std::sync::Mutex;

use wind_pi_kern::ports::channel::{ChannelPort, UiCommand, UiEvent};

/// Writes events to a sink with one framing rule.
pub struct LineChannel {
    sink: Mutex<Box<dyn Write + Send>>,
    /// Text mode writes `delta` events without a newline; every other event
    /// (and every event in json/rpc mode) is one line.
    text_mode: bool,
}

impl LineChannel {
    pub fn text() -> Self {
        Self::with_sink(Box::new(std::io::stdout()), true)
    }

    pub fn json() -> Self {
        Self::with_sink(Box::new(std::io::stdout()), false)
    }

    pub fn rpc() -> Self {
        Self::json()
    }

    pub fn with_sink(sink: Box<dyn Write + Send>, text_mode: bool) -> Self {
        Self {
            sink: Mutex::new(sink),
            text_mode,
        }
    }
}

impl ChannelPort for LineChannel {
    fn send(&self, event: &UiEvent) -> Result<(), String> {
        let mut sink = self
            .sink
            .lock()
            .map_err(|_| "the output channel lock is poisoned".to_string())?;
        sink.write_all(event.text.as_bytes())
            .map_err(|error| error.to_string())?;
        if !(self.text_mode && event.kind == "delta") {
            sink.write_all(b"\n").map_err(|error| error.to_string())?;
        }
        sink.flush().map_err(|error| error.to_string())
    }

    fn receive(&self) -> Option<UiCommand> {
        None
    }

    fn ready(&self) -> bool {
        true
    }

    fn close(&self) {}
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    struct Shared(Arc<Mutex<Vec<u8>>>);

    impl Write for Shared {
        fn write(&mut self, buffer: &[u8]) -> std::io::Result<usize> {
            self.0
                .lock()
                .expect("buffer lock")
                .extend_from_slice(buffer);
            Ok(buffer.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    fn channel(text_mode: bool) -> (LineChannel, Arc<Mutex<Vec<u8>>>) {
        let buffer = Arc::new(Mutex::new(Vec::new()));
        let channel = LineChannel::with_sink(Box::new(Shared(buffer.clone())), text_mode);
        (channel, buffer)
    }

    fn output(buffer: &Arc<Mutex<Vec<u8>>>) -> String {
        String::from_utf8(buffer.lock().expect("buffer lock").clone()).expect("utf-8")
    }

    #[test]
    fn text_mode_writes_deltas_without_a_newline() {
        let (channel, buffer) = channel(true);
        channel
            .send(&UiEvent {
                kind: "delta".to_string(),
                text: "hello".to_string(),
            })
            .unwrap();
        channel
            .send(&UiEvent {
                kind: "delta".to_string(),
                text: "\n".to_string(),
            })
            .unwrap();
        channel
            .send(&UiEvent {
                kind: "line".to_string(),
                text: "done".to_string(),
            })
            .unwrap();
        assert_eq!(output(&buffer), "hello\ndone\n");
    }

    #[test]
    fn json_mode_frames_every_event_on_its_own_line() {
        let (channel, buffer) = channel(false);
        channel
            .send(&UiEvent {
                kind: "json".to_string(),
                text: r#"{"type":"agent_start"}"#.to_string(),
            })
            .unwrap();
        channel
            .send(&UiEvent {
                kind: "json".to_string(),
                text: r#"{"type":"agent_end"}"#.to_string(),
            })
            .unwrap();
        assert_eq!(
            output(&buffer),
            "{\"type\":\"agent_start\"}\n{\"type\":\"agent_end\"}\n"
        );
    }

    #[test]
    fn a_channel_has_no_input_side() {
        let (channel, _buffer) = channel(true);
        assert!(channel.receive().is_none());
        assert!(channel.ready());
    }
}
