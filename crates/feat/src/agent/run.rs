//! The agent loop: stream one assistant response, run its tool calls, repeat.

use std::collections::HashMap;

use anyhow::{Result, bail};
use futures_util::future::join_all;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::agent::budget::{Action, Budget, WIND_DOWN_NOTE};
use crate::agent::events::AgentEvent;
use crate::agent::reflect::{Reflect, ReflectPolicy, Tried, TurnFacts};
use crate::agent::{AgentConfig, AgentContext, AgentListener};
use wind_pi_base::compaction::estimate_tokens;
use wind_pi_base::event::AssistantEvent;
use wind_pi_base::provider::Provider;
use wind_pi_base::pull::PullProvider;
use wind_pi_base::tools::{ToolContext, ToolOutput, ToolRegistry};
use wind_pi_base::types::{
    AssistantMessage, Content, Message, Model, StopReason, ToolCall, Usage, now_millis,
};
use wind_pi_kern::ports::provider::{ProviderPort, ProviderRequest};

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

/// Asks the reflector face (when present) or the built-in rule policy what to
/// do after a turn without tool calls. Returns the note to inject on retry.
fn reflect_note(
    config: &AgentConfig,
    message: &wind_pi_base::types::AssistantMessage,
    tried: &mut Tried,
) -> Option<String> {
    if let Some(face) = &config.reflector_face {
        use wind_pi_kern::ports::reflector::{TurnFacts as PortFacts, Verdict};
        let claimed = tried.claimed_names();
        let facts = PortFacts {
            turn: 0,
            stop_reason: message.stop_reason.as_str().to_string(),
            has_content: !message.content.is_empty(),
            tool_calls: 0,
            tried: claimed,
        };
        return match face.after_turn(&facts) {
            Verdict::Accept => None,
            Verdict::Retry(note) => {
                // Mirror the claim into the run-owned state so the same
                // correction is not offered twice.
                for adjust in [
                    crate::reflect::Adjust::Shorter,
                    crate::reflect::Adjust::Continue,
                    crate::reflect::Adjust::Nudge,
                ] {
                    if adjust.note() == note {
                        tried.claim(adjust);
                        break;
                    }
                }
                Some(note)
            }
            Verdict::Abandon(_) => None,
        };
    }
    let facts = TurnFacts {
        stop_reason: message.stop_reason,
        has_content: !message.content.is_empty(),
        tool_calls: 0,
    };
    match config.reflector.after_turn(&facts, tried) {
        Reflect::Retry(adjust) => Some(adjust.note().to_string()),
        Reflect::Accept => None,
    }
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
        .with_questions(config.questions.clone())
        .with_cancel(config.cancel.clone())
        .with_grants(config.grants.clone());
    let tool_specs = tools.specs();

    let mut turn = 0usize;
    let mut budget = Budget::new(config.max_turns);
    // Port state: the plugin is a pure policy, so this run owns the state.
    let mut wound_down = false;
    // One correction of each kind per run: a repeated correction that already
    // failed only spends tokens.
    let mut reflections = Tried::default();
    // `name|arguments` to how often this run has made that exact call.
    let mut repeated: HashMap<String, usize> = HashMap::new();
    loop {
        let budget_state = wind_pi_kern::ports::budget::BudgetState {
            turns: turn as u64,
            max_turns: config.max_turns as u64,
            used_tokens: 0,
            budget_tokens: config.context_tokens as u64,
            wound_down,
        };
        let decision = match &config.budget_face {
            Some(face) => match face.check(&budget_state) {
                wind_pi_kern::ports::budget::BudgetAction::Continue => Action::Continue,
                wind_pi_kern::ports::budget::BudgetAction::WindDown(note) => {
                    if note == WIND_DOWN_NOTE {
                        Action::WindDown
                    } else {
                        push_note(&note, context, listener);
                        Action::WindDown
                    }
                }
                wind_pi_kern::ports::budget::BudgetAction::Stop(_) => Action::Stop,
            },
            None => budget.check(turn),
        };
        match decision {
            Action::Continue => {}
            Action::WindDown => {
                wound_down = true;
                push_note(WIND_DOWN_NOTE, context, listener)
            }
            Action::Stop => break Ok(()),
        }
        if config.cancel.is_cancelled() {
            bail!("aborted");
        }
        inject(&config.queue.take_steering(), context, listener);
        listener.on_event(AgentEvent::TurnStart { turn });

        // Plan-driven execution: inject the current step as a note. Skipped in
        // the wind-down turn — the model has no tools left to do the work.
        if let Some(driver) = &config.plan_driver
            && !wound_down
        {
            let note = driver.lock().await.begin_turn();
            if !note.is_empty() {
                push_note(&note, context, listener);
            }
        }

        // The final turn has no tools: the model has to answer, not start new
        // work. The request borrows the transcript only while the provider
        // builds its wire body; the returned stream owns its data.
        let tools_allowed = if config.budget_face.is_some() {
            !wound_down
        } else {
            budget.tools_allowed()
        };
        let available_tools: &[wind_pi_base::types::ToolSpec] =
            if tools_allowed { &tool_specs } else { &[] };
        if let Some(hooks) = &config.hook_registry
            && let Some(hook) =
                hooks.resolve_typed_arc::<dyn wind_pi_kern::ports::hook::HookPort>("hook")
        {
            use wind_pi_kern::ports::hook::{HookEvent, HookVerdict};
            let payload =
                serde_json::json!({ "turn": turn, "messages": context.messages.len() }).to_string();
            if let HookVerdict::Deny(reason) =
                hook.on_event(&HookEvent::BeforeRequest(payload)).await
            {
                bail!("hook denied request: {reason}");
            }
        }
        let mut events =
            stream_with_retry(provider, model, config, context, available_tools).await?;

        let mut builder = ResponseBuilder::default();
        let mut aborted = false;
        loop {
            tokio::select! {
                biased;
                _ = config.cancel.cancelled() => {
                    aborted = true;
                    break;
                }
                event = events.recv() => match event {
                    Some(event) => builder.apply(event, listener)?,
                    None => break,
                },
            }
        }
        if aborted {
            builder.mark_incomplete("aborted", StopReason::Aborted);
        } else if builder.stop_reason.is_none() {
            // The stream closed without a completion marker. Keep what arrived
            // and mark it, instead of discarding a turn that may already hold
            // the user's answer.
            builder.mark_incomplete(
                "the model stream ended before the response was complete",
                StopReason::Error,
            );
        }

        let message = builder.finish(provider.name(), model);
        // A failure that produced nothing is just a failure: appending an empty
        // assistant message would only add noise to the transcript.
        if message.content.is_empty()
            && let Some(reason) = message.error_message.as_deref()
        {
            bail!("{reason}");
        }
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
            // A stream that broke after some text arrived can be continued
            // instead of losing that text and the turn with it.
            if let Some(note) = reflect_note(config, &message, &mut reflections) {
                push_note(&note, context, listener);
                turn += 1;
                continue;
            }
            bail!("{reason}");
        }
        if tool_calls.is_empty() {
            listener.on_event(AgentEvent::TurnEnd {
                message: &message,
                tool_results: &[],
            });
            if let Some(hooks) = &config.hook_registry
                && let Some(hook) =
                    hooks.resolve_typed_arc::<dyn wind_pi_kern::ports::hook::HookPort>("hook")
            {
                use wind_pi_kern::ports::hook::{HookEvent, HookVerdict};
                let payload = serde_json::json!({
                    "turn": turn,
                    "stop_reason": message.stop_reason.as_str(),
                })
                .to_string();
                if let HookVerdict::Deny(reason) =
                    hook.on_event(&HookEvent::AfterTurn(payload)).await
                {
                    bail!("hook ended the turn: {reason}");
                }
            }
            // An output limit that cut a reply made no tool call, so nothing is
            // fed back: the model has to be asked to try again shorter.
            if let Some(note) = reflect_note(config, &message, &mut reflections) {
                push_note(&note, context, listener);
                turn += 1;
                continue;
            }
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

        // The wind-down turn is tool-free, but a provider may still emit calls
        // it was not offered. Refuse them with error results (the transcript
        // must keep call/result pairing) and end the run.
        if !budget.tools_allowed() {
            let mut turn_results = Vec::new();
            for call in &tool_calls {
                let output =
                    ToolOutput::error("the turn budget is spent; no tool runs in the final turn");
                listener.on_event(AgentEvent::ToolExecutionEnd {
                    call,
                    output: &output,
                });
                let result_message = Message::ToolResult {
                    tool_call_id: call.id.clone(),
                    tool_name: call.name.clone(),
                    content: output.text,
                    images: Vec::new(),
                    is_error: true,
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
            return Ok(());
        }

        // A length stop means the model's output limit may have cut the
        // arguments short, so the batch fails instead of running half a call.
        let outputs = if message.stop_reason == StopReason::Length {
            tool_calls
                .iter()
                .map(|_| {
                    ToolOutput::error(
                        "the model's output limit cut off this tool call; send fewer or shorter \
                         arguments per call",
                    )
                })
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

        // Plan-driven execution: advance the running node with this turn's
        // facts. When every node settled, ask the goal loop to judge the
        // objective before ending the run.
        if let Some(driver) = &config.plan_driver {
            let tool_errors = turn_results
                .iter()
                .filter(|result| matches!(result, Message::ToolResult { is_error: true, .. }))
                .count();
            let text = message.text();
            let outcome = crate::plan_driver::TurnOutcome {
                turn,
                stop_reason: message.stop_reason,
                tool_calls: tool_calls.len(),
                tool_errors,
                assistant_text: &text,
                used_tokens: message.usage.total(),
                elapsed_ms: 0,
            };
            let decision = driver.lock().await.end_turn(outcome).await?;
            match decision {
                crate::plan_driver::DriverDecision::Continue => {}
                crate::plan_driver::DriverDecision::NeedApproval {
                    node_id,
                    tool,
                    risk,
                } => {
                    push_note(
                        &format!("Plan step '{node_id}' needs approval for {tool} ({risk})."),
                        context,
                        listener,
                    );
                }
                crate::plan_driver::DriverDecision::AllDone { verdict } => {
                    listener.on_event(AgentEvent::PlanVerdict { verdict: &verdict });
                    let mut handled = false;
                    if let Some(goal) = &config.goal_loop {
                        let mut goal = goal.lock().await;
                        if goal.enabled() {
                            let plan = driver.lock().await.plan().cloned();
                            if let Some(mut plan) = plan {
                                // The missing link: run the objective checks
                                // for each criterion and write evidence onto
                                // `goal_criteria[].verdict`, which is exactly
                                // what goal judgement reads.
                                goal.verify_criteria(&mut plan).await;
                                let spent = !budget.tools_allowed();
                                match goal.evaluate(&plan, spent) {
                                    crate::goal_loop::GoalDecision::Finish { outcome } => {
                                        goal.persist(&outcome);
                                        listener.on_event(AgentEvent::GoalOutcome {
                                            outcome: &outcome,
                                        });
                                        drop(goal);
                                        return Ok(());
                                    }
                                    crate::goal_loop::GoalDecision::Replan { feedback } => {
                                        let reason = feedback.unmet.join(", ");
                                        let replanned = goal.replan(&feedback).await;
                                        match replanned {
                                            Ok(new_plan) => {
                                                listener.on_event(AgentEvent::PlanReplanned {
                                                    revision: new_plan.revision,
                                                    reason: &reason,
                                                });
                                                goal.seed(&new_plan);
                                                drop(goal);
                                                driver.lock().await.adopt(new_plan);
                                                push_note(
                                                    "The goal is not met yet. A new plan follows; continue from the current state.",
                                                    context,
                                                    listener,
                                                );
                                                turn += 1;
                                                handled = true;
                                            }
                                            Err(error) => {
                                                push_note(
                                                    &format!(
                                                        "Replanning failed: {error}; stopping."
                                                    ),
                                                    context,
                                                    listener,
                                                );
                                                drop(goal);
                                                return Ok(());
                                            }
                                        }
                                    }
                                    crate::goal_loop::GoalDecision::Continue => {}
                                }
                            }
                        }
                    }
                    if !handled {
                        return Ok(());
                    }
                    if handled {
                        continue;
                    }
                }
            }
        }
        // The model cannot see how often it has already made a call, so the
        // count lives here; the note is injected at most once per run.
        for call in &tool_calls {
            *repeated
                .entry(format!("{}|{}", call.name, call.arguments))
                .or_default() += 1;
        }
        let most = repeated.values().copied().max().unwrap_or(0);
        if let Some(note) = config.reflector.repeated_call_note(most, &mut reflections) {
            push_note(note, context, listener);
        }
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
    // A tool whose component declared `concurrency-safe: false` owns shared
    // state, so it runs alone and never next to another call; everything else
    // still overlaps. Results come back in the provider's order either way, so
    // the transcript does not depend on which group a call fell into.
    let (exclusive, parallel): (Vec<usize>, Vec<usize>) =
        (0..calls.len()).partition(|index| !tools.concurrency_safe(&calls[*index].name));
    let batch = async {
        let mut results: Vec<Option<ToolOutput>> = (0..calls.len()).map(|_| None).collect();
        let outputs = join_all(
            parallel
                .iter()
                .map(|index| execute_tool_call(tools, context, &calls[*index])),
        )
        .await;
        for (index, output) in parallel.iter().zip(outputs) {
            results[*index] = Some(output);
        }
        for index in exclusive {
            results[index] = Some(execute_tool_call(tools, context, &calls[index]).await);
        }
        results.into_iter().flatten().collect::<Vec<_>>()
    };
    tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(anyhow::anyhow!("aborted")),
        results = batch => Ok(results),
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
    tools: &[wind_pi_base::types::ToolSpec],
) -> Result<tokio::sync::mpsc::UnboundedReceiver<AssistantEvent>> {
    // The provider is reached through its port: a built-in today, a WASM or
    // process plugin later, with the same stream handling either way.
    let port = PullProvider::new(provider, model.clone());
    let start = request_start(&context.messages, config.context_tokens);
    match open_port_stream(
        &port,
        &config.system_prompt,
        &context.messages[start..],
        tools,
    )
    .await
    {
        Ok(events) => Ok(events),
        Err(error) if is_context_overflow(&error.to_string()) => {
            wind_pi_base::compaction::compact_now(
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
            open_port_stream(&port, &config.system_prompt, &context.messages, tools).await
        }
        Err(error) => Err(error),
    }
}

/// Opens one stream through the provider port and turns its chunks back into
/// the events the loop consumes.
async fn open_port_stream<P: Provider>(
    port: &PullProvider<'_, P>,
    system_prompt: &str,
    messages: &[Message],
    tools: &[wind_pi_base::types::ToolSpec],
) -> Result<tokio::sync::mpsc::UnboundedReceiver<AssistantEvent>> {
    let request = ProviderRequest {
        model: String::new(),
        system_prompt: system_prompt.to_string(),
        messages: serde_json::to_string(messages)
            .map_err(|error| anyhow::anyhow!("could not encode the transcript: {error}"))?,
        tools: port_tools(tools),
    };
    let mut stream = port
        .start(&request)
        .await
        .map_err(|error| anyhow::anyhow!("{error}"))?;
    let (sender, receiver) = tokio::sync::mpsc::unbounded_channel();
    tokio::spawn(async move {
        loop {
            let batch = stream.next(64).await;
            if batch.is_empty() {
                break;
            }
            for chunk in batch {
                if let Some(event) = wind_pi_base::pull::decode(chunk)
                    && sender.send(event).is_err()
                {
                    return;
                }
            }
        }
    });
    Ok(receiver)
}

/// Encodes the request's tool declarations for the port.
fn port_tools(tools: &[wind_pi_base::types::ToolSpec]) -> String {
    let values: Vec<Value> = tools
        .iter()
        .map(|tool| {
            json!({
                "id": tool.name,
                "brief": tool.brief,
                "description": tool.description,
                "parameters": tool.parameters.to_string(),
            })
        })
        .collect();
    Value::Array(values).to_string()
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

/// Appends a harness correction as a user turn.
///
/// Providers disagree about a second system message, and this is a correction
/// from the harness rather than a new goal, so it goes in as a user turn.
fn push_note(note: &str, context: &mut AgentContext, listener: &mut dyn AgentListener) {
    let message = Message::User {
        content: note.to_string(),
        images: Vec::new(),
        timestamp: now_millis(),
    };
    inject(&[message], context, listener);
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
/// until the estimate fits 90% of the context window. Tool calls and their
/// results always stay together because cuts fall on user messages.
///
/// This is the backstop for a single run that outgrows the window between two
/// prompts: compaction runs at 80% before each prompt, so reaching 90% means a
/// long turn left no time to summarize, and dropping beats failing the request.
fn request_start(messages: &[Message], context_tokens: usize) -> usize {
    if context_tokens == 0 {
        return 0;
    }
    let budget = context_tokens - context_tokens / 10;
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
    /// Why the response is incomplete, if it is.
    failure: Option<String>,
}

impl ResponseBuilder {
    fn apply(&mut self, event: AssistantEvent, listener: &mut dyn AgentListener) -> Result<()> {
        // Everything after a failure is noise: the provider reports one error
        // and then closes the stream.
        if self.failure.is_some() {
            return Ok(());
        }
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
            AssistantEvent::Error { message } => {
                self.mark_incomplete(&message, StopReason::Error);
            }
        }
        Ok(())
    }

    /// Ends the response early while keeping what already arrived.
    ///
    /// Tool calls are dropped on purpose: a call whose arguments may have been
    /// cut off must not reach the transcript, because the next request would
    /// then carry a `tool_call` that never produces a result and every provider
    /// rejects that shape.
    fn mark_incomplete(&mut self, reason: &str, stop_reason: StopReason) {
        if self.failure.is_none() {
            self.failure = Some(reason.to_string());
        }
        self.stop_reason = Some(stop_reason);
        self.content
            .retain(|content| !matches!(content, Content::ToolCall(_)));
        self.pending.clear();
    }

    fn finish(self, provider: &str, model: &Model) -> AssistantMessage {
        AssistantMessage {
            content: self.content,
            provider: provider.to_string(),
            model: model.id.clone(),
            usage: self.usage,
            stop_reason: self.stop_reason.unwrap_or(StopReason::Stop),
            error_message: self.failure,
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
    use std::sync::{Arc, Mutex};

    use tokio::sync::mpsc::UnboundedReceiver;
    use tokio::sync::mpsc::unbounded_channel;
    use tokio_util::sync::CancellationToken;

    use super::*;
    use wind_pi_base::provider::ChatRequest;
    use wind_pi_base::tools::read::ReadTool;
    use wind_pi_base::tools::write::WriteTool;
    use wind_pi_base::tools::{Tool, ToolFuture};
    use wind_pi_base::types::ToolSpec;

    /// A provider that replays scripted event batches, one batch per request.
    struct ScriptedProvider {
        scripts: Mutex<VecDeque<Vec<AssistantEvent>>>,
        /// `tools.len()` of every request, in order.
        request_tools: Mutex<Vec<usize>>,
    }

    impl ScriptedProvider {
        fn new(scripts: Vec<Vec<AssistantEvent>>) -> Self {
            Self {
                scripts: Mutex::new(scripts.into()),
                request_tools: Mutex::new(Vec::new()),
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
            request: ChatRequest<'_>,
        ) -> impl std::future::Future<Output = Result<UnboundedReceiver<AssistantEvent>>> + Send + 'static
        {
            self.request_tools
                .lock()
                .expect("request lock")
                .push(request.tools.len());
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
            grants: wind_pi_base::tools::Grants::new(),
            questions: None,
            queue: crate::agent::MessageQueue::new(),
            compaction: wind_pi_base::compaction::CompactionSettings::default(),
            reflector: crate::agent::reflect::Reflector::None,
            budget_face: None,
            reflector_face: None,
            hook_registry: None,
            plan_driver: None,
            goal_loop: None,
        }
    }

    fn unique_dir(name: &str) -> std::path::PathBuf {
        crate::test_support::temp_dir(&format!("loop-{name}"))
    }

    /// A tool that records how many copies of itself were running at once.
    ///
    /// `execute_tools` decides overlap from `concurrency_safe`, so the probe
    /// counts live calls itself; the counter is the assertion.
    struct OverlapProbe {
        name: &'static str,
        safe: bool,
        live: std::sync::Arc<std::sync::atomic::AtomicUsize>,
        peak: std::sync::Arc<std::sync::atomic::AtomicUsize>,
        order: std::sync::Arc<Mutex<Vec<String>>>,
    }

    impl Tool for OverlapProbe {
        fn name(&self) -> &str {
            self.name
        }

        fn spec(&self) -> ToolSpec {
            ToolSpec {
                name: self.name.to_string(),
                brief: None,
                description: String::new(),
                parameters: json!({ "type": "object" }),
            }
        }

        fn concurrency_safe(&self) -> bool {
            self.safe
        }

        fn execute<'a>(
            &'a self,
            arguments: &'a Value,
            _context: &'a ToolContext,
        ) -> ToolFuture<'a> {
            let live = self.live.clone();
            let peak = self.peak.clone();
            let order = self.order.clone();
            let label = arguments
                .get("label")
                .and_then(Value::as_str)
                .unwrap_or("?")
                .to_string();
            Box::pin(async move {
                use std::sync::atomic::Ordering::SeqCst;
                let now = live.fetch_add(1, SeqCst) + 1;
                peak.fetch_max(now, SeqCst);
                order.lock().expect("order lock").push(label.clone());
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                live.fetch_sub(1, SeqCst);
                Ok(ToolOutput::ok(label))
            })
        }
    }

    #[derive(Default)]
    struct OverlapHandles {
        live: std::sync::Arc<std::sync::atomic::AtomicUsize>,
        peak: std::sync::Arc<std::sync::atomic::AtomicUsize>,
        order: std::sync::Arc<Mutex<Vec<String>>>,
    }

    fn probe(name: &'static str, safe: bool) -> (Box<dyn Tool>, OverlapHandles) {
        let handles = OverlapHandles::default();
        let tool = OverlapProbe {
            name,
            safe,
            live: handles.live.clone(),
            peak: handles.peak.clone(),
            order: handles.order.clone(),
        };
        (Box::new(tool), handles)
    }

    fn probe_calls(name: &str, labels: &[&str]) -> Vec<ToolCall> {
        labels
            .iter()
            .enumerate()
            .map(|(index, label)| ToolCall {
                id: format!("call_{index}"),
                name: name.to_string(),
                arguments: json!({ "label": label }),
                arguments_error: None,
            })
            .collect()
    }

    #[tokio::test]
    async fn calls_that_share_state_run_one_at_a_time() {
        use std::sync::atomic::Ordering::SeqCst;
        let (tool, handles) = probe("exclusive", false);
        let registry = ToolRegistry::new(vec![tool]);
        let context = ToolContext::new(".");
        let calls = probe_calls("exclusive", &["a", "b"]);
        let cancel = CancellationToken::new();

        let outputs = execute_tools(&registry, &context, &calls, &cancel)
            .await
            .unwrap();

        assert_eq!(outputs.len(), 2);
        // Never two at once, and never reordered against the provider's list.
        assert_eq!(handles.peak.load(SeqCst), 1);
        assert_eq!(handles.order.lock().unwrap().as_slice(), ["a", "b"]);
        assert_eq!(outputs[0].text, "a");
        assert_eq!(outputs[1].text, "b");
    }

    #[tokio::test]
    async fn calls_that_do_not_share_state_still_overlap() {
        use std::sync::atomic::Ordering::SeqCst;
        let (tool, handles) = probe("parallel", true);
        let registry = ToolRegistry::new(vec![tool]);
        let context = ToolContext::new(".");
        let calls = probe_calls("parallel", &["a", "b"]);
        let cancel = CancellationToken::new();

        let outputs = execute_tools(&registry, &context, &calls, &cancel)
            .await
            .unwrap();

        assert_eq!(handles.peak.load(SeqCst), 2, "both calls ran at once");
        assert_eq!(outputs.len(), 2);
        assert_eq!(outputs[0].text, "a");
        assert_eq!(outputs[1].text, "b");
    }

    #[tokio::test]
    async fn an_exclusive_call_keeps_its_slot_in_the_result_list() {
        let (exclusive, _) = probe("exclusive", false);
        let (parallel, _) = probe("parallel", true);
        let registry = ToolRegistry::new(vec![exclusive, parallel]);
        let context = ToolContext::new(".");
        let mut calls = probe_calls("parallel", &["p1"]);
        calls.extend(probe_calls("exclusive", &["e1"]));
        calls.push(ToolCall {
            id: "call_2".to_string(),
            name: "parallel".to_string(),
            arguments: json!({ "label": "p2" }),
            arguments_error: None,
        });
        let cancel = CancellationToken::new();

        let outputs = execute_tools(&registry, &context, &calls, &cancel)
            .await
            .unwrap();

        let texts: Vec<&str> = outputs.iter().map(|output| output.text.as_str()).collect();
        assert_eq!(texts, ["p1", "e1", "p2"]);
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
    async fn keeps_partial_text_when_the_stream_breaks() {
        let dir = unique_dir("partial");
        let provider = ScriptedProvider::new(vec![vec![
            AssistantEvent::TextDelta {
                delta: "half an answer".to_string(),
            },
            AssistantEvent::Error {
                message: "connection reset".to_string(),
            },
        ]]);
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

        assert!(error.to_string().contains("connection reset"));
        assert_eq!(context.messages.len(), 1, "the partial turn is kept");
        let Message::Assistant(message) = &context.messages[0] else {
            panic!("expected an assistant message");
        };
        assert_eq!(message.text(), "half an answer");
        assert_eq!(message.stop_reason, StopReason::Error);
        assert_eq!(message.error_message.as_deref(), Some("connection reset"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_broken_stream_never_leaves_a_call_without_its_result() {
        let dir = unique_dir("partial-call");
        // A complete call arrives, then the stream dies. Executing it would put
        // a `tool_call` in the transcript with no result behind it, which every
        // provider rejects on the next request.
        let provider = ScriptedProvider::new(vec![vec![
            AssistantEvent::ToolCallStart {
                index: 0,
                id: "call_1".to_string(),
                name: "read".to_string(),
            },
            AssistantEvent::ToolCallEnd {
                index: 0,
                arguments: json!({ "path": "a.txt" }).to_string(),
            },
            AssistantEvent::Error {
                message: "connection reset".to_string(),
            },
        ]]);
        let tools = ToolRegistry::new(vec![]);
        let mut context = AgentContext::new();
        let mut listener = Recorder::default();

        let _ = run_agent_loop(
            &provider,
            &test_model(),
            &tools,
            &config(&dir, 5),
            &mut context,
            &mut listener,
        )
        .await
        .unwrap_err();

        // Nothing arrived but the call itself, so nothing is kept at all.
        assert!(context.messages.is_empty(), "empty turns are not appended");
        assert!(
            listener.tool_calls.is_empty(),
            "the call was never executed"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_stream_that_ends_without_a_marker_keeps_its_text() {
        let dir = unique_dir("no-marker");
        let provider = ScriptedProvider::new(vec![vec![AssistantEvent::TextDelta {
            delta: "truncated".to_string(),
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

        assert!(
            error
                .to_string()
                .contains("before the response was complete")
        );
        let Message::Assistant(message) = &context.messages[0] else {
            panic!("expected an assistant message");
        };
        assert_eq!(message.text(), "truncated");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A reply cut off by the output limit made no tool call, so nothing is fed
    /// back: the reflector asks for a shorter answer instead of ending the run
    /// with half a reply.
    #[tokio::test]
    async fn a_truncated_reply_is_retried_shorter() {
        let dir = unique_dir("reflect-shorter");
        let provider = ScriptedProvider::new(vec![
            vec![
                AssistantEvent::TextDelta {
                    delta: "half an answer".to_string(),
                },
                AssistantEvent::Done {
                    stop_reason: StopReason::Length,
                    usage: Usage::default(),
                },
            ],
            done_text("the whole answer"),
        ]);
        let tools = ToolRegistry::new(vec![]);
        let mut context = AgentContext::new();
        let mut listener = Recorder::default();
        let mut config = config(&dir, 8);
        config.reflector = crate::agent::reflect::Reflector::Rule;

        run_agent_loop(
            &provider,
            &test_model(),
            &tools,
            &config,
            &mut context,
            &mut listener,
        )
        .await
        .unwrap();

        let notes: Vec<&str> = context
            .messages
            .iter()
            .filter_map(|message| match message {
                Message::User { content, .. } => Some(content.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(notes.len(), 1);
        assert!(notes[0].contains("cut off"), "{}", notes[0]);
        assert!(listener.text.contains("the whole answer"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// With the reflector off, a truncated reply ends the run as before.
    #[tokio::test]
    async fn without_a_reflector_a_truncated_reply_just_ends() {
        let dir = unique_dir("reflect-off");
        let provider = ScriptedProvider::new(vec![vec![
            AssistantEvent::TextDelta {
                delta: "half an answer".to_string(),
            },
            AssistantEvent::Done {
                stop_reason: StopReason::Length,
                usage: Usage::default(),
            },
        ]]);
        let tools = ToolRegistry::new(vec![]);
        let mut context = AgentContext::new();
        let mut listener = Recorder::default();

        run_agent_loop(
            &provider,
            &test_model(),
            &tools,
            &config(&dir, 8),
            &mut context,
            &mut listener,
        )
        .await
        .unwrap();

        assert_eq!(context.messages.len(), 1, "no note was injected");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The turn limit no longer fails the run: the model gets one final turn
    /// without tools to land, and the run then ends normally.
    #[tokio::test]
    async fn winds_down_at_the_turn_limit() {
        let dir = unique_dir("turns");
        std::fs::write(dir.join("a.txt"), "a").unwrap();
        let provider = ScriptedProvider::new(vec![read_call("a.txt"), done_text("done")]);
        let tools = ToolRegistry::new(vec![Box::new(ReadTool)]);
        let mut context = AgentContext::new();
        let mut listener = Recorder::default();

        run_agent_loop(
            &provider,
            &test_model(),
            &tools,
            &config(&dir, 1),
            &mut context,
            &mut listener,
        )
        .await
        .unwrap();

        // The first request advertises the tool; the final turn does not.
        assert_eq!(
            provider
                .request_tools
                .lock()
                .expect("request lock")
                .as_slice(),
            [1, 0]
        );
        let notes: Vec<&str> = context
            .messages
            .iter()
            .filter_map(|message| match message {
                Message::User { content, .. } => Some(content.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(notes.len(), 1);
        assert!(notes[0].contains("Turn budget reached"), "{}", notes[0]);
        assert_eq!(listener.text, "done");
        assert_eq!(listener.tool_results.len(), 1);
        assert!(!listener.tool_results[0].is_error);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A provider that emits a call in the tool-free turn is refused, not
    /// executed, and the run still ends cleanly.
    #[tokio::test]
    async fn refuses_tools_in_the_wind_down_turn() {
        let dir = unique_dir("turns-refuse");
        std::fs::write(dir.join("a.txt"), "a").unwrap();
        let provider = ScriptedProvider::new(vec![read_call("a.txt"), read_call("a.txt")]);
        let tools = ToolRegistry::new(vec![Box::new(ReadTool)]);
        let mut context = AgentContext::new();
        let mut listener = Recorder::default();

        run_agent_loop(
            &provider,
            &test_model(),
            &tools,
            &config(&dir, 1),
            &mut context,
            &mut listener,
        )
        .await
        .unwrap();

        assert_eq!(listener.tool_results.len(), 2);
        assert!(!listener.tool_results[0].is_error);
        assert!(listener.tool_results[1].is_error);
        assert!(
            listener.tool_results[1]
                .text
                .contains("turn budget is spent"),
            "{}",
            listener.tool_results[1].text
        );
        // assistant, tool result, wind-down note, final assistant, refused result.
        assert_eq!(context.messages.len(), 5);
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

        let Message::ToolResult {
            content, is_error, ..
        } = &context.messages[1]
        else {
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

    struct PlanPort {
        plan: Mutex<Option<wind_pi_base::plan::Plan>>,
        records: Mutex<Vec<String>>,
        outcome: Mutex<Option<wind_pi_base::plan::GoalOutcome>>,
    }

    impl PlanPort {
        fn new(plan: wind_pi_base::plan::Plan) -> Self {
            Self {
                plan: Mutex::new(Some(plan)),
                records: Mutex::new(Vec::new()),
                outcome: Mutex::new(None),
            }
        }
    }

    impl crate::plan_driver::PlanDriverPort for PlanPort {
        fn snapshot(&self) -> Option<Result<wind_pi_base::plan::Plan, String>> {
            self.plan.lock().unwrap().clone().map(Ok)
        }
        fn record(&self, plan: &wind_pi_base::plan::Plan, node_id: &str) -> Result<(), String> {
            *self.plan.lock().unwrap() = Some(plan.clone());
            self.records.lock().unwrap().push(node_id.to_string());
            Ok(())
        }
        fn record_verdict(&self, _v: &wind_pi_base::plan::PlanVerdict) -> Result<(), String> {
            Ok(())
        }
        fn record_goal_outcome(
            &self,
            outcome: &wind_pi_base::plan::GoalOutcome,
        ) -> Result<(), String> {
            *self.outcome.lock().unwrap() = Some(outcome.clone());
            Ok(())
        }
    }

    struct NoVerify;
    impl crate::verifier::VerifierPort for NoVerify {
        fn verify<'a>(
            &'a self,
            _a: &'a wind_pi_base::plan::Acceptance,
        ) -> crate::verifier::VerifyFuture<'a> {
            Box::pin(async {
                Ok(wind_pi_base::plan::VerifyEvidence {
                    passed: true,
                    detail: String::new(),
                    exit_code: Some(0),
                    elapsed_ms: 0,
                })
            })
        }
    }

    #[tokio::test]
    async fn the_loop_drives_a_plan_to_completion() {
        use wind_pi_base::plan::{NodeKind, NodeStatus, Plan, PlanNode};
        let node = PlanNode {
            id: "a".into(),
            title: "Do a".into(),
            kind: NodeKind::Step,
            status: NodeStatus::Pending,
            attempt: 0,
            max_attempts: 2,
            depends_on: Vec::new(),
            tool_hint: None,
            blocked: None,
            result: None,
            acceptance: None,
            verdict: None,
            started_at_ms: None,
            finished_at_ms: None,
        };
        let port = Arc::new(PlanPort::new(Plan::new("o", vec![node])));
        let driver = crate::plan_driver::PlanDriver::new(port.clone(), Arc::new(NoVerify));
        let dir = unique_dir("plan-loop");
        std::fs::write(dir.join("note.txt"), "file contents").unwrap();
        let mut config = config(&dir, 10);
        config.plan_driver = Some(Arc::new(tokio::sync::Mutex::new(driver)));
        let provider = ScriptedProvider::new(vec![read_call("note.txt")]);
        let tools = ToolRegistry::new(vec![Box::new(ReadTool)]);
        let mut context = AgentContext::new();
        let mut listener = Recorder::default();
        run_agent_loop(
            &provider,
            &test_model(),
            &tools,
            &config,
            &mut context,
            &mut listener,
        )
        .await
        .expect("run completes");
        let _ = std::fs::remove_dir_all(&dir);
        let records = port.records.lock().unwrap().clone();
        assert!(
            records.contains(&"a".to_string()),
            "node started and completed: {records:?}"
        );
        assert_eq!(
            port.plan
                .lock()
                .unwrap()
                .as_ref()
                .unwrap()
                .node("a")
                .unwrap()
                .status,
            NodeStatus::Done
        );
    }

    #[tokio::test]
    async fn a_goal_run_reaches_achieved_end_to_end() {
        use wind_pi_base::plan::{Acceptance, GoalCriterion, NodeKind, NodeStatus, Plan, PlanNode};
        // One step plus one objective criterion whose acceptance the (always
        // passing) verifier can prove. Before the fix, goal_criteria[].verdict
        // was never written, so this could only end at Unreachable.
        let node = PlanNode {
            id: "a".into(),
            title: "Do a".into(),
            kind: NodeKind::Step,
            status: NodeStatus::Pending,
            attempt: 0,
            max_attempts: 2,
            depends_on: Vec::new(),
            tool_hint: None,
            blocked: None,
            result: None,
            acceptance: None,
            verdict: None,
            started_at_ms: None,
            finished_at_ms: None,
        };
        let plan = Plan::new("o", vec![node]).with_criterion(GoalCriterion {
            id: "done-1".into(),
            text: "artifact exists".into(),
            acceptance: Acceptance::Artifact {
                path: "out".into(),
                min_bytes: None,
            },
            is_required: true,
            verdict: None,
        });
        let port = Arc::new(PlanPort::new(plan));
        let driver = crate::plan_driver::PlanDriver::new(port.clone(), Arc::new(NoVerify));
        let goal = crate::goal_loop::GoalLoop::new(
            Arc::new(crate::planning::NoPlanner),
            port.clone(),
            Arc::new(NoVerify),
            2,
            true,
        );
        let dir = unique_dir("goal-achieved");
        std::fs::write(dir.join("note.txt"), "file contents").unwrap();
        let mut config = config(&dir, 10);
        config.plan_driver = Some(Arc::new(tokio::sync::Mutex::new(driver)));
        config.goal_loop = Some(Arc::new(tokio::sync::Mutex::new(goal)));
        let provider = ScriptedProvider::new(vec![read_call("note.txt")]);
        let tools = ToolRegistry::new(vec![Box::new(ReadTool)]);
        let mut context = AgentContext::new();
        let mut listener = Recorder::default();
        run_agent_loop(
            &provider,
            &test_model(),
            &tools,
            &config,
            &mut context,
            &mut listener,
        )
        .await
        .expect("goal run completes");
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(
            *port.outcome.lock().unwrap(),
            Some(wind_pi_base::plan::GoalOutcome::Achieved),
            "the goal must actually be reached"
        );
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
