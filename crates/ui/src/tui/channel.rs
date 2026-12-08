//! The TUI's `channel` face: render events encoded as one UI event each.
//!
//! The port carries `{kind, text}` only, so this module owns the encoding of
//! the TUI's render events (the approval and question requests are host
//! interactions, not render events, and keep their own path). Encoding the
//! event here is what lets the front end be replaced without touching the
//! agent bridge.

use serde::{Deserialize, Serialize};
use tokio::sync::mpsc::UnboundedSender;

use wind_pi_base::ai::types::Usage;
use wind_pi_feat::memory::MemoryEntry;
use wind_pi_kern::ports::channel::{ChannelPort, UiCommand, UiEvent as PortEvent};

use super::app::{RestoredSession, UiEvent};

/// One render event as data. Every field is serde-friendly, so the event can
/// cross the port.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RenderEvent {
    TextDelta {
        delta: String,
    },
    ToolStart {
        id: String,
        name: String,
        summary: String,
        args: String,
    },
    ToolEnd {
        id: String,
        ok: bool,
        elapsed: f64,
        summary: String,
        detail: String,
    },
    AssistantMessage {
        input: u64,
        output: u64,
        cache_read: u64,
        cache_write: u64,
        has_tool_calls: bool,
    },
    Notice {
        text: String,
    },
    CompactionDone {
        ok: bool,
        text: String,
    },
    MemoryExtracted {
        ok: bool,
        entries: Vec<MemoryEntry>,
        error: Option<String>,
    },
    ShellDone {
        ok: bool,
        text: String,
    },
    SessionRestored {
        ok: bool,
        messages: Vec<wind_pi_base::ai::types::Message>,
        name: Option<String>,
        notice: String,
        error: Option<String>,
    },
    ShareDone {
        ok: bool,
        text: String,
    },
    PromptDone {
        ok: bool,
        text: String,
    },
    ComponentsChanged,
}

impl RenderEvent {
    /// Encodes one render event for the port.
    pub fn encode(&self) -> String {
        serde_json::to_string(self).expect("render events serialise")
    }

    /// Decodes one render event from the port.
    pub fn decode(text: &str) -> Option<UiEvent> {
        serde_json::from_str::<Self>(text).ok().map(Self::into_ui)
    }

    fn into_ui(self) -> UiEvent {
        match self {
            Self::TextDelta { delta } => UiEvent::TextDelta(delta),
            Self::ToolStart {
                id,
                name,
                summary,
                args,
            } => UiEvent::ToolStart {
                id,
                name,
                summary,
                args,
            },
            Self::ToolEnd {
                id,
                ok,
                elapsed,
                summary,
                detail,
            } => UiEvent::ToolEnd {
                id,
                ok,
                elapsed,
                summary,
                detail,
            },
            Self::AssistantMessage {
                input,
                output,
                cache_read,
                cache_write,
                has_tool_calls,
            } => UiEvent::AssistantMessage {
                usage: Usage {
                    input,
                    output,
                    cache_read,
                    cache_write,
                },
                has_tool_calls,
            },
            Self::Notice { text } => UiEvent::Notice(text),
            Self::CompactionDone { ok, text } => {
                UiEvent::CompactionDone(result(ok, text))
            }
            Self::MemoryExtracted {
                ok,
                entries,
                error,
            } => UiEvent::MemoryExtracted(if ok {
                Ok(entries)
            } else {
                Err(error.unwrap_or_default())
            }),
            Self::ShellDone { ok, text } => UiEvent::ShellDone(result(ok, text)),
            Self::SessionRestored {
                ok,
                messages,
                name,
                notice,
                error,
            } => UiEvent::SessionRestored(if ok {
                Ok(RestoredSession {
                    messages,
                    name,
                    notice,
                })
            } else {
                Err(error.unwrap_or_default())
            }),
            Self::ShareDone { ok, text } => UiEvent::ShareDone(result(ok, text)),
            Self::PromptDone { ok, text } => {
                UiEvent::PromptDone(if ok { Ok(()) } else { Err(text) })
            }
            Self::ComponentsChanged => UiEvent::ComponentsChanged,
        }
    }

    /// Builds the render event for one UI event; `None` for host interactions
    /// (approvals and questions), which do not travel through the channel.
    pub fn from_ui(event: &UiEvent) -> Option<Self> {
        Some(match event {
            UiEvent::TextDelta(delta) => Self::TextDelta {
                delta: delta.clone(),
            },
            UiEvent::ToolStart {
                id,
                name,
                summary,
                args,
            } => Self::ToolStart {
                id: id.clone(),
                name: name.clone(),
                summary: summary.clone(),
                args: args.clone(),
            },
            UiEvent::ToolEnd {
                id,
                ok,
                elapsed,
                summary,
                detail,
            } => Self::ToolEnd {
                id: id.clone(),
                ok: *ok,
                elapsed: *elapsed,
                summary: summary.clone(),
                detail: detail.clone(),
            },
            UiEvent::AssistantMessage {
                usage,
                has_tool_calls,
            } => Self::AssistantMessage {
                input: usage.input,
                output: usage.output,
                cache_read: usage.cache_read,
                cache_write: usage.cache_write,
                has_tool_calls: *has_tool_calls,
            },
            UiEvent::Notice(text) => Self::Notice { text: text.clone() },
            UiEvent::CompactionDone(result) => Self::CompactionDone {
                ok: result.is_ok(),
                text: result.clone().unwrap_or_else(|error| error),
            },
            UiEvent::MemoryExtracted(result) => Self::MemoryExtracted {
                ok: result.is_ok(),
                entries: result.clone().unwrap_or_default(),
                error: result.clone().err(),
            },
            UiEvent::ShellDone(result) => Self::ShellDone {
                ok: result.is_ok(),
                text: result.clone().unwrap_or_else(|error| error),
            },
            UiEvent::SessionRestored(result) => Self::SessionRestored {
                ok: result.is_ok(),
                messages: result
                    .as_ref()
                    .map(|session| session.messages.clone())
                    .unwrap_or_default(),
                name: result
                    .as_ref()
                    .ok()
                    .and_then(|session| session.name.clone()),
                notice: result
                    .as_ref()
                    .map(|session| session.notice.clone())
                    .unwrap_or_default(),
                error: result.as_ref().err().cloned(),
            },
            UiEvent::ShareDone(result) => Self::ShareDone {
                ok: result.is_ok(),
                text: result.clone().unwrap_or_else(|error| error),
            },
            UiEvent::PromptDone(result) => Self::PromptDone {
                ok: result.is_ok(),
                text: result.clone().err().unwrap_or_default(),
            },
            UiEvent::ComponentsChanged => Self::ComponentsChanged,
            UiEvent::ApprovalRequest(_) | UiEvent::QuestionRequest(_) => return None,
        })
    }
}

fn result(ok: bool, text: String) -> Result<String, String> {
    if ok { Ok(text) } else { Err(text) }
}

/// The TUI channel: render events in, interface events out.
pub struct TuiChannel {
    tx: UnboundedSender<UiEvent>,
}

impl TuiChannel {
    pub fn new(tx: UnboundedSender<UiEvent>) -> Self {
        Self { tx }
    }
}

impl ChannelPort for TuiChannel {
    fn send(&self, event: &PortEvent) -> Result<(), String> {
        let ui = RenderEvent::decode(&event.text)
            .ok_or_else(|| format!("the interface event {} is not known", event.kind))?;
        self.tx
            .send(ui)
            .map_err(|_| "the interface is gone".to_string())
    }

    fn receive(&self) -> Option<UiCommand> {
        None
    }

    fn ready(&self) -> bool {
        !self.tx.is_closed()
    }

    fn close(&self) {}
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::sync::mpsc::unbounded_channel;

    fn round_trip(event: RenderEvent) -> RenderEvent {
        RenderEvent::from_ui(&RenderEvent::decode(&event.encode()).expect("decode"))
            .expect("render event")
    }

    #[test]
    fn text_and_tool_events_round_trip() {
        for event in [
            RenderEvent::TextDelta {
                delta: "hi".to_string(),
            },
            RenderEvent::ToolStart {
                id: "call_1".to_string(),
                name: "read".to_string(),
                summary: "read a file".to_string(),
                args: "{}".to_string(),
            },
            RenderEvent::ToolEnd {
                id: "call_1".to_string(),
                ok: true,
                elapsed: 1.5,
                summary: "read".to_string(),
                detail: "contents".to_string(),
            },
        ] {
            assert_eq!(round_trip(event.clone()), event);
        }
    }

    #[test]
    fn results_keep_ok_and_error() {
        for event in [
            RenderEvent::CompactionDone {
                ok: true,
                text: "compacted".to_string(),
            },
            RenderEvent::CompactionDone {
                ok: false,
                text: "failed".to_string(),
            },
            RenderEvent::PromptDone {
                ok: false,
                text: "boom".to_string(),
            },
            RenderEvent::ShellDone {
                ok: true,
                text: "done".to_string(),
            },
            RenderEvent::ShareDone {
                ok: true,
                text: "posted".to_string(),
            },
            RenderEvent::MemoryExtracted {
                ok: true,
                entries: Vec::new(),
                error: None,
            },
        ] {
            assert_eq!(round_trip(event.clone()), event);
        }
    }

    #[test]
    fn usage_survives_the_round_trip() {
        let event = RenderEvent::AssistantMessage {
            input: 1,
            output: 2,
            cache_read: 3,
            cache_write: 4,
            has_tool_calls: true,
        };
        assert_eq!(round_trip(event.clone()), event);
    }

    #[test]
    fn a_restored_session_keeps_its_text() {
        let event = RenderEvent::SessionRestored {
            ok: true,
            messages: Vec::new(),
            name: Some("work".to_string()),
            notice: "resumed".to_string(),
            error: None,
        };
        assert_eq!(round_trip(event.clone()), event);
    }

    #[test]
    fn host_interactions_are_not_render_events() {
        let request = wind_pi_base::tools::ApprovalRequest {
            tool: "bash".to_string(),
            risk: "high".to_string(),
            summary: "run".to_string(),
            responder: tokio::sync::oneshot::channel().0,
        };
        assert!(RenderEvent::from_ui(&UiEvent::ApprovalRequest(request)).is_none());
    }

    #[test]
    fn the_channel_delivers_to_the_interface() {
        let (tx, mut rx) = unbounded_channel();
        let channel = TuiChannel::new(tx);
        channel
            .send(&PortEvent {
                kind: "ui".to_string(),
                text: RenderEvent::Notice {
                    text: "hello".to_string(),
                }
                .encode(),
            })
            .expect("send");
        let received = rx.try_recv().expect("event");
        assert_eq!(
            RenderEvent::from_ui(&received),
            Some(RenderEvent::Notice {
                text: "hello".to_string()
            })
        );
        assert!(channel.ready());
        assert!(channel.receive().is_none());
    }
}
