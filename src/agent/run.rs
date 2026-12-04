//! The agent loop: stream one assistant response, run its tool calls, repeat.

use std::collections::HashMap;

use anyhow::{Result, bail};
use futures_util::future::join_all;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::agent::events::AgentEvent;
use crate::compaction::estimate_tokens;
use crate::agent::{AgentConfig, AgentContext, AgentListener};
use crate::ai::ChatRequest;
use crate::ai::Provider;
use crate::ai::event::AssistantEvent;
use crate::ai::types::{
    AssistantMessage, Content, Message, Model, StopReason, ToolCall, Usage, now_millis,
};
use crate::tools::{ToolContext, ToolOutput, ToolRegistry};

/// Runs turns until the model stops calling tools.
///
/// Every assistant message and tool result is appended to `context.messages`,
/// so the transcript survives across calls to this function. Provider failures
pub async fn run_agent_loop<P: Provider>(
    provider: &P,
    model: &Model,
    tools: &ToolRegistry,
    config: &AgentConfig,
    context: &mut AgentContext,
    listener: &mut dyn AgentListener,
) -> Result<()> {
    listener.on_event(AgentEvent::AgentStart);
    let result = run_loop(provider, model, tools, config, context, listener).await;
    listener.on_event(AgentEvent::AgentEnd);
    result
}

async fn run_loop<P: Provider>(
    provider: &P,
    model: &Model,
    tools: &ToolRegistry,
    config: &AgentConfig,
    context: &mut AgentContext,
    listener: &mut dyn AgentListener,
) -> Result<()> {
    let tool_context = ToolContext::new(config.cwd.clone())
        .with_approval(config.approval.clone())
        .with_questions(config.questions.clone());
    let tool_specs = tools.specs();

    let mut turn = 0usize;
    loop {
        if config.max_turns > 0 && turn >= config.max_turns {
            bail!("reached the maximum number of turns ({})", config.max_turns);
        }
        if config.cancel.is_cancelled() {
            bail!("aborted");
        }
        inject(&config.queue.take_steering(), context, listener);
        listener.on_event(AgentEvent::TurnStart { turn });

        // The request borrows the transcript only while the provider builds its
        // wire body; the returned stream owns its data.
        let mut events =
            stream_with_retry(provider, model, config, context, &tool_specs).await?;

        let mut builder = ResponseBuilder::default();
        loop {
            tokio::select! {
                biased;
                _ = config.cancel.cancelled() => bail!("aborted"),
                event = events.recv() => match event {
                    Some(event) => builder.apply(event, listener)?,
                    None => break,
                },
            }
        }
        if builder.stop_reason.is_none() {
            bail!("the model stream ended before the response was complete");
        }

        let message = builder.finish(provider.name(), model);
        let tool_calls = message.tool_calls();
        let assistant_entry = Message::Assistant(message.clone());
        context.messages.push(assistant_entry.clone());
        listener.on_event(AgentEvent::MessageEnd {
            message: &assistant_entry,
        });

        if matches!(message.stop_reason, StopReason::Error | StopReason::Aborted) {
            let reason = message
                .error_message
                .clone()
                .unwrap_or_else(|| message.stop_reason.as_str().to_string());
            listener.on_event(AgentEvent::TurnEnd {
                message: &message,
                tool_results: &[],
            });
            bail!("{reason}");
        }
        if tool_calls.is_empty() {
            listener.on_event(AgentEvent::TurnEnd {
                message: &message,
                tool_results: &[],
            });
            let follow_up = config.queue.take_follow_up();
            if follow_up.is_empty() {
                return Ok(());
            }
            inject(&follow_up, context, listener);
            turn += 1;
            continue;
        }

        for call in &tool_calls {
            listener.on_event(AgentEvent::ToolExecutionStart { call });
        }

        // A length stop means the model's output limit may have cut the
        // arguments short, so the batch fails instead of running half a call.
        let outputs = if message.stop_reason == StopReason::Length {
            tool_calls
                .iter()
                .map(|_| ToolOutput::error("the model's output limit cut off this tool call"))
                .collect()
        } else {
            match execute_tools(tools, &tool_context, &tool_calls, &config.cancel).await {
                Ok(outputs) => outputs,
                Err(_) => {
                    let mut turn_results = Vec::new();
                    for call in &tool_calls {
                        let output = ToolOutput::error("Tool execution aborted");
                        listener.on_event(AgentEvent::ToolExecutionEnd {
                            call,
                            output: &output,
                        });
                        let result_message = aborted_result(call);
                        context.messages.push(result_message.clone());
                        listener.on_event(AgentEvent::MessageEnd {
                            message: &result_message,
                        });
                        turn_results.push(result_message);
                    }
                    listener.on_event(AgentEvent::TurnEnd {
                        message: &message,
                        tool_results: &turn_results,
                    });
                    bail!("aborted");
                }
            }
        };

        let mut turn_results = Vec::new();
        for (call, output) in tool_calls.iter().zip(outputs) {
            listener.on_event(AgentEvent::ToolExecutionEnd {
                call,
                output: &output,
            });
            let result_message = Message::ToolResult {
                tool_call_id: call.id.clone(),
                tool_name: call.name.clone(),
                content: output.text,
                images: output.images,
                is_error: output.is_error,
                timestamp: now_millis(),
            };
            context.messages.push(result_message.clone());
            listener.on_event(AgentEvent::MessageEnd {
                message: &result_message,
            });
            turn_results.push(result_message);
        }
        listener.on_event(AgentEvent::TurnEnd {
            message: &message,
            tool_results: &turn_results,
        });
        turn += 1;
    }
}
/// which lets the bash tool kill its process tree as it is dropped.
async fn execute_tools(
    tools: &ToolRegistry,
    context: &ToolContext,
    calls: &[ToolCall],
    cancel: &CancellationToken,
) -> Result<Vec<ToolOutput>> {
    let futures: Vec<_> = calls
        .iter()
        .map(|call| execute_tool_call(tools, context, call))
        .collect();
    tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(anyhow::anyhow!("aborted")),
        results = join_all(futures) => Ok(results),
    }
}

/// Executes one call, turning malformed arguments into an error result.
async fn execute_tool_call(
    tools: &ToolRegistry,
    context: &ToolContext,
    call: &ToolCall,
) -> ToolOutput {
    match &call.arguments_error {
        Some(error) => ToolOutput::error(error.clone()),
        None => tools.execute(&call.name, &call.arguments, context).await,
    }
}

/// Streams one response. An overflow error compacts the transcript once and
/// retries, so a long session recovers instead of failing the turn.
async fn stream_with_retry<P: Provider>(
    provider: &P,
    model: &Model,
    config: &AgentConfig,
    context: &mut AgentContext,
    tools: &[crate::ai::types::ToolSpec],
) -> Result<tokio::sync::mpsc::UnboundedReceiver<AssistantEvent>> {
    let start = request_start(&context.messages, config.context_tokens);
    let request = ChatRequest {
        system_prompt: &config.system_prompt,
        messages: &context.messages[start..],
        tools,
    };
    match provider.stream(model, request).await {
        Ok(events) => Ok(events),
        Err(error) if is_context_overflow(&error.to_string()) => {
            crate::compaction::compact_now(
                provider,
                model,
                &mut context.messages,
                None,
                &config.compaction,
            )
            .await
            .map_err(|compact_error| {
                anyhow::anyhow!("context overflow; compaction failed: {compact_error:#}")
            })?;
            let request = ChatRequest {
                system_prompt: &config.system_prompt,
                messages: &context.messages,
                tools,
            };
            provider.stream(model, request).await
        }
        Err(error) => Err(error),
    }
}

/// Provider wording for a request that exceeds the model's context window.
fn is_context_overflow(message: &str) -> bool {
    let message = message.to_ascii_lowercase();
    [
        "context length",
        "context window",
        "too many tokens",
        "maximum context",
        "prompt is too long",
        "exceeds the maximum",
        "reduce the length",
        "input is too long",
    ]
    .iter()
    .any(|marker| message.contains(marker))
}

/// Appends queued user messages to the transcript and reports them to the
/// front end, which persists them with the session.
fn inject(messages: &[Message], context: &mut AgentContext, listener: &mut dyn AgentListener) {
    for message in messages {
        context.messages.push(message.clone());
        listener.on_message(message);
    }
}

/// The tool result recorded for calls skipped because the run was aborted.
fn aborted_result(call: &ToolCall) -> Message {
    Message::ToolResult {
        tool_call_id: call.id.clone(),
        tool_name: call.name.clone(),
        content: "Tool execution aborted".to_string(),
        images: Vec::new(),
        is_error: true,
        timestamp: now_millis(),
    }
}

/// Index of the first message to send: whole turns are dropped from the front
/// until the estimate fits 80% of the context window. Tool calls and their
/// results always stay together because cuts fall on user messages.
fn request_start(messages: &[Message], context_tokens: usize) -> usize {
    if context_tokens == 0 {
        return 0;
    }
    let budget = context_tokens - context_tokens / 5;
    if estimate_tokens(messages) <= budget {
        return 0;
    }
    let last_user = messages
        .iter()
        .rposition(|message| matches!(message, Message::User { .. }))
        .unwrap_or(0);
    let mut start = messages.len();
    while start > last_user {
        let Some(previous) = messages[..start]
            .iter()
            .rposition(|message| matches!(message, Message::User { .. }))
        else {
            break;
        };
        if estimate_tokens(&messages[previous..]) > budget {
            break;
        }
        start = previous;
    }
    if start == messages.len() {
        return last_user;
    }
    start
}

struct PendingToolCall {
    id: String,
    name: String,
    arguments: String,
}

/// Accumulates provider events into one assistant message.
#[derive(Default)]
struct ResponseBuilder {
    content: Vec<Content>,
    pending: HashMap<usize, PendingToolCall>,
    stop_reason: Option<StopReason>,
    usage: Usage,
}

impl ResponseBuilder {
    fn apply(&mut self, event: AssistantEvent, listener: &mut dyn AgentListener) -> Result<()> {
        match event {
            AssistantEvent::TextDelta { delta } => {
                listener.on_event(AgentEvent::TextDelta { delta: &delta });
                match self.content.last_mut() {
                    Some(Content::Text(text)) => text.push_str(&delta),
                    _ => self.content.push(Content::Text(delta)),
                }
            }
            AssistantEvent::ThinkingDelta { delta } => {
                listener.on_event(AgentEvent::ThinkingDelta { delta: &delta });
                match self.content.last_mut() {
                    Some(Content::Thinking(thinking)) => thinking.push_str(&delta),
                    _ => self.content.push(Content::Thinking(delta)),
                }
            }
            AssistantEvent::ToolCallStart { index, id, name } => {
                let id = if id.is_empty() {
                    format!("call_{index}")
                } else {
                    id
                };
                self.pending.insert(
                    index,
                    PendingToolCall {
                        id,
                        name,
                        arguments: String::new(),
                    },
                );
            }
            AssistantEvent::ToolCallDelta { index, delta } => {
                if let Some(pending) = self.pending.get_mut(&index) {
                    pending.arguments.push_str(&delta);
                }
            }
            AssistantEvent::ToolCallEnd { index, arguments } => {
                if let Some(pending) = self.pending.remove(&index) {
                    self.content
                        .push(Content::ToolCall(build_tool_call(pending, arguments)));
                }
            }
            AssistantEvent::Done { stop_reason, usage } => {
                self.stop_reason = Some(stop_reason);
                self.usage = usage;
            }
            AssistantEvent::Error { message } => bail!("{message}"),
        }
        Ok(())
    }

    fn finish(self, provider: &str, model: &Model) -> AssistantMessage {
        AssistantMessage {
            content: self.content,
            provider: provider.to_string(),
            model: model.id.clone(),
            usage: self.usage,
            stop_reason: self.stop_reason.unwrap_or(StopReason::Stop),
            error_message: None,
            timestamp: now_millis(),
        }
    }
}

fn build_tool_call(pending: PendingToolCall, arguments: String) -> ToolCall {
    let (parsed, error) = match serde_json::from_str::<Value>(&arguments) {
        Ok(value) if value.is_object() => (value, None),
        Ok(_) => (
            json!({}),
            Some("tool call arguments must be a JSON object".to_string()),
        ),
        Err(parse_error) => (
            json!({}),
            Some(format!(
                "tool call arguments are not valid JSON ({parse_error}): {arguments}"
            )),
        ),
    };
    ToolCall {
        id: pending.id,
        name: pending.name,
        arguments: parsed,
        arguments_error: error,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::Mutex;

    use tokio::sync::mpsc::UnboundedReceiver;
    use tokio::sync::mpsc::unbounded_channel;
    use tokio_util::sync::CancellationToken;

    use super::*;
    use crate::ai::ChatRequest;
    use crate::tools::read::ReadTool;
    use crate::tools::write::WriteTool;

    /// A provider that replays scripted event batches, like pi's faux provider.
    struct ScriptedProvider {
        scripts: Mutex<VecDeque<Vec<AssistantEvent>>>,
    }

    impl ScriptedProvider {
        fn new(scripts: Vec<Vec<AssistantEvent>>) -> Self {
            Self {
                scripts: Mutex::new(scripts.into()),
            }
        }
    }

    impl Provider for ScriptedProvider {
        fn name(&self) -> &'static str {
            "scripted"
        }

        fn stream(
            &self,
            _model: &Model,
            _request: ChatRequest<'_>,
        ) -> impl std::future::Future<Output = Result<UnboundedReceiver<AssistantEvent>>> + Send + 'static
        {
            let events = {
                let mut scripts = self.scripts.lock().expect("script lock");
                scripts.pop_front().unwrap_or_default()
            };
            async move {
                let (sender, receiver) = unbounded_channel();
                for event in events {
                    let _ = sender.send(event);
                }
                Ok(receiver)
            }
        }
    }

    #[derive(Default)]
    struct Recorder {
        text: String,
        tool_calls: Vec<String>,
        tool_results: Vec<ToolOutput>,
    }

    impl AgentListener for Recorder {
        fn on_text_delta(&mut self, delta: &str) {
            self.text.push_str(delta);
        }

        fn on_tool_start(&mut self, call: &ToolCall) {
            self.tool_calls.push(call.name.clone());
        }

        fn on_tool_end(&mut self, _call: &ToolCall, output: &ToolOutput) {
            self.tool_results.push(output.clone());
        }
    }

    fn test_model() -> Model {
        Model {
            id: "test-model".to_string(),
            base_url: "http://localhost".to_string(),
            api_key: "test-key".to_string(),
            max_tokens: None,
            temperature: None,
            thinking: None,
        }
    }

    fn config(cwd: &std::path::Path, max_turns: usize) -> AgentConfig {
        AgentConfig {
            system_prompt: "You are a test agent.".to_string(),
            max_turns,
            cwd: cwd.to_path_buf(),
            cancel: CancellationToken::new(),
            context_tokens: 128_000,
            approval: None,
            questions: None,
            queue: crate::agent::MessageQueue::new(),
            compaction: crate::compaction::CompactionSettings::default(),
        }
    }

    fn unique_dir(name: &str) -> std::path::PathBuf {
        crate::test_support::temp_dir(&format!("loop-{name}"))
    }

    fn done_text(text: &str) -> Vec<AssistantEvent> {
        vec![
            AssistantEvent::TextDelta {
                delta: text.to_string(),
            },
            AssistantEvent::Done {
                stop_reason: StopReason::Stop,
                usage: Usage::default(),
            },
        ]
    }

    fn read_call(path: &str) -> Vec<AssistantEvent> {
        vec![
            AssistantEvent::ToolCallStart {
                index: 0,
                id: "call_1".to_string(),
                name: "read".to_string(),
            },
            AssistantEvent::ToolCallEnd {
                index: 0,
                arguments: json!({ "path": path }).to_string(),
            },
            AssistantEvent::Done {
                stop_reason: StopReason::ToolUse,
                usage: Usage {
                    input: 10,
                    output: 5,
                    cache_read: 0,
                    cache_write: 0,
                },
            },
        ]
    }

    #[tokio::test]
    async fn returns_a_plain_text_response() {
        let dir = unique_dir("text");
        let provider = ScriptedProvider::new(vec![done_text("done")]);
        let tools = ToolRegistry::new(vec![]);
        let mut context = AgentContext::new();
        let mut listener = Recorder::default();

        run_agent_loop(
            &provider,
            &test_model(),
            &tools,
            &config(&dir, 5),
            &mut context,
            &mut listener,
        )
        .await
        .unwrap();

        assert_eq!(listener.text, "done");
        assert_eq!(context.messages.len(), 1);
        let Message::Assistant(message) = &context.messages[0] else {
            panic!("expected an assistant message");
        };
        assert_eq!(message.text(), "done");
        assert_eq!(message.stop_reason, StopReason::Stop);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn executes_a_tool_call_and_feeds_the_result_back() {
        let dir = unique_dir("tool");
        std::fs::write(dir.join("note.txt"), "file contents").unwrap();
        let provider = ScriptedProvider::new(vec![read_call("note.txt"), done_text("read it")]);
        let tools = ToolRegistry::new(vec![Box::new(ReadTool)]);
        let mut context = AgentContext::new();
        let mut listener = Recorder::default();

        run_agent_loop(
            &provider,
            &test_model(),
            &tools,
            &config(&dir, 5),
            &mut context,
            &mut listener,
        )
        .await
        .unwrap();

        assert_eq!(listener.tool_calls, vec!["read".to_string()]);
        assert_eq!(listener.tool_results.len(), 1);
        assert_eq!(listener.tool_results[0].text, "file contents");
        assert_eq!(context.messages.len(), 3);
        let Message::ToolResult {
            content,
            is_error,
            tool_call_id,
            ..
        } = &context.messages[1]
        else {
            panic!("expected a tool result");
        };
        assert_eq!(content, "file contents");
        assert!(!is_error);
        assert_eq!(tool_call_id, "call_1");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn reports_a_provider_error() {
        let dir = unique_dir("error");
        let provider = ScriptedProvider::new(vec![vec![AssistantEvent::Error {
            message: "upstream failed".to_string(),
        }]]);
        let tools = ToolRegistry::new(vec![]);
        let mut context = AgentContext::new();
        let mut listener = Recorder::default();

        let error = run_agent_loop(
            &provider,
            &test_model(),
            &tools,
            &config(&dir, 5),
            &mut context,
            &mut listener,
        )
        .await
        .unwrap_err();

        assert!(error.to_string().contains("upstream failed"));
        assert!(context.messages.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn stops_at_the_turn_limit() {
        let dir = unique_dir("turns");
        let provider = ScriptedProvider::new(vec![read_call("a.txt"), read_call("b.txt")]);
        let tools = ToolRegistry::new(vec![]);
        let mut context = AgentContext::new();
        let mut listener = Recorder::default();

        let error = run_agent_loop(
            &provider,
            &test_model(),
            &tools,
            &config(&dir, 2),
            &mut context,
            &mut listener,
        )
        .await
        .unwrap_err();

        assert!(error.to_string().contains("maximum number of turns"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn fails_a_call_with_invalid_json_arguments() {
        let dir = unique_dir("badargs");
        let provider = ScriptedProvider::new(vec![
            vec![
                AssistantEvent::ToolCallStart {
                    index: 0,
                    id: "call_1".to_string(),
                    name: "read".to_string(),
                },
                AssistantEvent::ToolCallEnd {
                    index: 0,
                    arguments: "{not json".to_string(),
                },
                AssistantEvent::Done {
                    stop_reason: StopReason::ToolUse,
                    usage: Usage::default(),
                },
            ],
            done_text("ok"),
        ]);
        let tools = ToolRegistry::new(vec![Box::new(ReadTool)]);
        let mut context = AgentContext::new();
        let mut listener = Recorder::default();

        run_agent_loop(
            &provider,
            &test_model(),
            &tools,
            &config(&dir, 5),
            &mut context,
            &mut listener,
        )
        .await
        .unwrap();

        let Message::ToolResult { content, is_error, .. } = &context.messages[1] else {
            panic!("expected a tool result");
        };
        assert!(is_error);
        assert!(content.contains("not valid JSON"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn does_not_execute_tool_calls_cut_off_by_the_output_limit() {
        let dir = unique_dir("length");
        let provider = ScriptedProvider::new(vec![
            vec![
                AssistantEvent::ToolCallStart {
                    index: 0,
                    id: "call_1".to_string(),
                    name: "write".to_string(),
                },
                AssistantEvent::ToolCallEnd {
                    index: 0,
                    arguments: json!({ "path": "out.txt", "content": "partial" }).to_string(),
                },
                AssistantEvent::Done {
                    stop_reason: StopReason::Length,
                    usage: Usage::default(),
                },
            ],
            done_text("done"),
        ]);
        let tools = ToolRegistry::new(vec![Box::new(WriteTool)]);
        let mut context = AgentContext::new();
        let mut listener = Recorder::default();

        run_agent_loop(
            &provider,
            &test_model(),
            &tools,
            &config(&dir, 5),
            &mut context,
            &mut listener,
        )
        .await
        .unwrap();

        assert!(!dir.join("out.txt").exists());
        let Message::ToolResult { is_error, .. } = &context.messages[1] else {
            panic!("expected a tool result");
        };
        assert!(is_error);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn keeps_the_full_transcript_under_the_budget() {
        let messages = vec![Message::User {
            content: "short".to_string(),
            images: Vec::new(),
            timestamp: 0,
        }];
        assert_eq!(request_start(&messages, 128_000), 0);
    }

    #[test]
    fn drops_old_turns_to_fit_the_budget() {
        let messages = vec![
            Message::User {
                content: "old ".repeat(1_000),
                images: Vec::new(),
                timestamp: 0,
            },
            Message::Assistant(AssistantMessage {
                content: vec![Content::Text("old answer".repeat(500))],
                provider: "test".to_string(),
                model: "m".to_string(),
                usage: Usage::default(),
                stop_reason: StopReason::Stop,
                error_message: None,
                timestamp: 0,
            }),
            Message::User {
                content: "new".to_string(),
                images: Vec::new(),
                timestamp: 0,
            },
        ];
        assert_eq!(request_start(&messages, 200), 2);
    }

    #[test]
    fn recognizes_provider_overflow_wording() {
        assert!(is_context_overflow(
            "This model's maximum context length is 128000 tokens"
        ));
        assert!(is_context_overflow("prompt is too long: 210000 tokens"));
        assert!(is_context_overflow("input is too long for the model"));
        assert!(!is_context_overflow("invalid api key"));
        assert!(!is_context_overflow("connection reset by peer"));
    }

    #[test]
    fn keeps_the_latest_turn_even_when_it_exceeds_the_budget() {
        let messages = vec![
            Message::User {
                content: "old".to_string(),
                images: Vec::new(),
                timestamp: 0,
            },
            Message::User {
                content: "huge ".repeat(10_000),
                images: Vec::new(),
                timestamp: 0,
            },
        ];
        assert_eq!(request_start(&messages, 100), 1);
    }
}
