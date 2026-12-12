//! The ask_question tool: puts one question to the user and returns the answer.

use anyhow::bail;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::tools::{Tool, ToolContext, ToolFuture, ToolOutput, parse_arguments};
use crate::types::ToolSpec;

const MAX_OPTIONS: usize = 9;

#[derive(Debug, Deserialize)]
struct AskArguments {
    question: String,
    #[serde(default)]
    options: Vec<String>,
}

pub struct AskQuestionTool;

impl Tool for AskQuestionTool {
    fn name(&self) -> &str {
        "ask_question"
    }

    fn risk(&self) -> crate::risk::RiskLevel {
        crate::risk::RiskLevel::None
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "ask_question".to_string(),
            brief: None,
            description: "Ask the user one question and wait for the answer. Use it when the \
                          request is ambiguous or a decision needs a human. `options` offers up to \
                          nine choices; the user can still answer in their own words. Returns \
                          `User answer: ...`, or an error result when nobody is available to \
                          answer (scripted or RPC runs) so the run never blocks."
                .to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "question": { "type": "string", "description": "The question to ask" },
                    "options": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Suggested answers, at most nine"
                    }
                },
                "required": ["question"]
            }),
        }
    }

    fn execute<'a>(&'a self, arguments: &'a Value, context: &'a ToolContext) -> ToolFuture<'a> {
        Box::pin(async move {
            let args: AskArguments = parse_arguments(arguments, "ask_question")?;
            if args.question.trim().is_empty() {
                bail!("question must not be empty");
            }
            if args.options.len() > MAX_OPTIONS {
                bail!("ask_question accepts at most {MAX_OPTIONS} options");
            }
            let Some(handle) = context.questions() else {
                return Ok(ToolOutput::error(
                    "ask_question needs an interactive session; ask the question in plain text \
                     instead",
                ));
            };
            match handle.ask(args.question, args.options).await {
                Some(answer) if !answer.trim().is_empty() => {
                    Ok(ToolOutput::ok(format!("User answer: {}", answer.trim())))
                }
                Some(_) => Ok(ToolOutput::error("The user submitted an empty answer.")),
                None => Ok(ToolOutput::error(
                    "The user dismissed the question without answering.",
                )),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::sync::mpsc;

    fn context(cwd: &std::path::Path) -> ToolContext {
        ToolContext::new(cwd)
    }

    #[tokio::test]
    async fn answers_come_back_to_the_model() {
        let dir = crate::test_support::temp_dir("ask-question");
        let (tx, mut rx) = mpsc::unbounded_channel();
        let context = context(&dir).with_questions(Some(crate::tools::QuestionHandle::new(tx)));
        tokio::spawn(async move {
            let request = rx.recv().await.expect("question arrives");
            assert_eq!(request.question, "Which file?");
            assert_eq!(request.options, vec!["a".to_string()]);
            let _ = request.responder.send(Some("b".to_string()));
        });
        let output = AskQuestionTool
            .execute(
                &json!({"question": "Which file?", "options": ["a"]}),
                &context,
            )
            .await
            .unwrap();
        assert!(!output.is_error);
        assert_eq!(output.text, "User answer: b");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn without_a_front_end_the_tool_fails_fast() {
        let dir = crate::test_support::temp_dir("ask-question-none");
        let output = AskQuestionTool
            .execute(&json!({"question": "Which file?"}), &context(&dir))
            .await
            .unwrap();
        assert!(output.is_error);
        assert!(output.text.contains("interactive session"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn dismissal_is_an_error_result() {
        let dir = crate::test_support::temp_dir("ask-question-dismiss");
        let (tx, mut rx) = mpsc::unbounded_channel();
        let context = context(&dir).with_questions(Some(crate::tools::QuestionHandle::new(tx)));
        tokio::spawn(async move {
            let request = rx.recv().await.expect("question arrives");
            let _ = request.responder.send(None);
        });
        let output = AskQuestionTool
            .execute(&json!({"question": "Continue?"}), &context)
            .await
            .unwrap();
        assert!(output.is_error);
        assert!(output.text.contains("dismissed"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
