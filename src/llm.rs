//! The extraction call: salient conversation in, typed memories out.
//!
//! Behind a trait so the pipeline can be tested without a network or an API
//! key — extraction quality is the product's biggest risk, and a test suite
//! that needs credentials is a test suite nobody runs.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

/// Cheapest capable model; extraction is high-volume and low-difficulty.
/// Overridable because model names move faster than releases do.
const DEFAULT_MODEL: &str = "claude-haiku-4-5";
const API_URL: &str = "https://api.anthropic.com/v1/messages";
const API_VERSION: &str = "2023-06-01";
/// Enough for ~10 memories; the cap is a cost guard, not a quality knob.
const MAX_TOKENS: u32 = 4096;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Extracted {
    pub content: String,
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub subject: Option<String>,
    #[serde(default = "half")]
    pub confidence: f64,
    /// What this fact appears to replace, in the model's words. A hint for the
    /// dedup pass, never trusted on its own.
    #[serde(default)]
    pub supersedes_hint: Option<String>,
}

fn half() -> f64 {
    0.5
}

/// One extraction pass. The only thing the pipeline needs from an LLM.
pub trait Extractor: Send + Sync {
    fn extract(&self, conversation: &str) -> Result<Vec<Extracted>>;
    /// Shown in `noesis status` so a user can see whose key is being spent.
    fn describe(&self) -> String;
}

/// Which credentials the daemon found in its environment.
///
/// Ambient keys are the default path for this audience: a coding agent almost
/// always runs with one already exported.
pub enum Credentials {
    Anthropic { key: String, model: String },
    Missing,
}

impl Credentials {
    pub fn detect() -> Self {
        match std::env::var("ANTHROPIC_API_KEY") {
            Ok(key) if !key.trim().is_empty() => Self::Anthropic {
                key,
                model: std::env::var("NOESIS_EXTRACT_MODEL")
                    .unwrap_or_else(|_| DEFAULT_MODEL.to_string()),
            },
            _ => Self::Missing,
        }
    }

    pub fn extractor(self) -> Option<Box<dyn Extractor>> {
        match self {
            Self::Anthropic { key, model } => Some(Box::new(Anthropic::new(key, model))),
            Self::Missing => None,
        }
    }
}

pub struct Anthropic {
    key: String,
    model: String,
    agent: ureq::Agent,
}

impl Anthropic {
    pub fn new(key: String, model: String) -> Self {
        let agent: ureq::Agent = ureq::Agent::config_builder()
            // Extraction is off the hot path, so patience is cheap; a hung
            // request that never returns is not.
            .timeout_global(Some(std::time::Duration::from_secs(120)))
            .http_status_as_error(false)
            .build()
            .into();
        Self { key, model, agent }
    }

    fn request_body(&self, conversation: &str) -> serde_json::Value {
        serde_json::json!({
            "model": self.model,
            "max_tokens": MAX_TOKENS,
            "system": SYSTEM_PROMPT,
            // Forcing the tool is what makes the output a schema, not prose.
            "tool_choice": { "type": "tool", "name": "record_memories" },
            "tools": [{
                "name": "record_memories",
                "description": "Record the durable memories found in this conversation.",
                "strict": true,
                "input_schema": MEMORY_SCHEMA.clone(),
            }],
            "messages": [{ "role": "user", "content": conversation }],
        })
    }
}

impl Extractor for Anthropic {
    fn extract(&self, conversation: &str) -> Result<Vec<Extracted>> {
        let mut resp = self
            .agent
            .post(API_URL)
            .header("x-api-key", &self.key)
            .header("anthropic-version", API_VERSION)
            .header("content-type", "application/json")
            .send_json(self.request_body(conversation))
            .context("calling the Anthropic API")?;

        let status = resp.status();
        let body: serde_json::Value = resp
            .body_mut()
            .read_json()
            .context("reading the response")?;
        if !status.is_success() {
            let detail = body
                .pointer("/error/message")
                .and_then(|m| m.as_str())
                .unwrap_or("no detail");
            // 401/403 mean the key is wrong and retrying will never help;
            // the runner reads this to decide whether to back off or park.
            anyhow::bail!("anthropic api {status}: {detail}");
        }
        parse_response(&body)
    }

    fn describe(&self) -> String {
        format!("anthropic ({})", self.model)
    }
}

/// Pull the forced tool call out of a response.
fn parse_response(body: &serde_json::Value) -> Result<Vec<Extracted>> {
    // A refusal or a token cap yields no tool call; treat both as "nothing
    // worth remembering here" rather than as a failure to retry forever.
    if let Some(reason) = body.get("stop_reason").and_then(|r| r.as_str())
        && (reason == "refusal" || reason == "max_tokens")
    {
        tracing::warn!("extraction stopped early: {reason}");
    }

    let Some(input) = body
        .get("content")
        .and_then(|c| c.as_array())
        .and_then(|blocks| {
            blocks
                .iter()
                .find(|b| b.get("type").and_then(|t| t.as_str()) == Some("tool_use"))
        })
        .and_then(|b| b.get("input"))
    else {
        return Ok(Vec::new());
    };

    let memories = input
        .get("memories")
        .cloned()
        .unwrap_or(serde_json::json!([]));
    let mut out: Vec<Extracted> =
        serde_json::from_value(memories).context("extraction did not match the schema")?;

    // The schema cannot express numeric bounds, so clamp here.
    for m in &mut out {
        m.confidence = m.confidence.clamp(0.0, 1.0);
        m.subject = m.subject.take().filter(|s| !s.trim().is_empty());
    }
    out.retain(|m| !m.content.trim().is_empty() && crate::store::KINDS.contains(&m.kind.as_str()));
    Ok(out)
}

static MEMORY_SCHEMA: std::sync::LazyLock<serde_json::Value> = std::sync::LazyLock::new(|| {
    serde_json::json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["memories"],
        "properties": {
            "memories": {
                "type": "array",
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["content", "type", "subject", "confidence", "supersedes_hint"],
                    "properties": {
                        "content": {
                            "type": "string",
                            "description": "One self-contained sentence, understandable months from now with no other context."
                        },
                        "type": {
                            "type": "string",
                            "enum": ["episodic", "semantic", "procedural"],
                            "description": "episodic: what happened and when. semantic: a fact or preference that stays true. procedural: how the user works, or a rule learned from a mistake."
                        },
                        "subject": {
                            "type": ["string", "null"],
                            "description": "Two to four words naming the topic, e.g. 'package manager'. Facts sharing a subject replace each other, so reuse the obvious wording."
                        },
                        "confidence": {
                            "type": "number",
                            "description": "0 to 1. Below 0.5 will be discarded, so omit rather than guess."
                        },
                        "supersedes_hint": {
                            "type": ["string", "null"],
                            "description": "The earlier fact this replaces, if the conversation shows one changing. Null otherwise."
                        }
                    }
                }
            }
        }
    })
});

const SYSTEM_PROMPT: &str = "\
You extract durable memories from a transcript of a developer working with an AI coding agent.

You are building a memory that will be read back weeks later, when this conversation is \
long forgotten. Record only what would still matter then:

- decisions and the reason behind them ('we chose Postgres over Mongo because of the \
  reporting queries')
- stated preferences and constraints ('never force-push to main', 'budget is $50K')
- facts about the person, their stack, and their project
- how they work: their review habits, their conventions, rules learned from a mistake

Ignore the process of the work itself. The fact that a file was read, a test was run, a \
command failed and was retried, or that the agent explained something the user already \
knows — none of that is memory. If a conversation is entirely process, return no memories \
at all; that is a correct and common answer.

Prefer few, high-value entries over many. Ten shallow memories are worse than two real \
ones, because everything you record will be retrieved later and compete for the agent's \
attention.

Write each memory as one self-contained sentence in the third person about the user or \
project. Do not write 'as discussed above' or refer to this conversation. Never invent \
specifics that were not said.";

#[cfg(test)]
pub mod mock {
    use super::*;
    use std::sync::Mutex;

    /// Records what it was asked and replies with whatever the test queued.
    pub struct MockExtractor {
        pub replies: Mutex<Vec<Result<Vec<Extracted>, String>>>,
        pub seen: Mutex<Vec<String>>,
    }

    impl MockExtractor {
        pub fn returning(memories: Vec<Extracted>) -> Self {
            Self {
                replies: Mutex::new(vec![Ok(memories)]),
                seen: Mutex::new(Vec::new()),
            }
        }

        pub fn failing(message: &str) -> Self {
            Self {
                replies: Mutex::new(vec![Err(message.to_string())]),
                seen: Mutex::new(Vec::new()),
            }
        }
    }

    impl Extractor for MockExtractor {
        fn extract(&self, conversation: &str) -> Result<Vec<Extracted>> {
            self.seen.lock().unwrap().push(conversation.to_string());
            let mut replies = self.replies.lock().unwrap();
            match if replies.len() > 1 {
                replies.remove(0)
            } else {
                replies[0].clone()
            } {
                Ok(v) => Ok(v),
                Err(e) => anyhow::bail!("{e}"),
            }
        }

        fn describe(&self) -> String {
            "mock".into()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tool_use_response(input: serde_json::Value) -> serde_json::Value {
        serde_json::json!({
            "stop_reason": "tool_use",
            "content": [
                {"type": "text", "text": "here is what I found"},
                {"type": "tool_use", "id": "toolu_1", "name": "record_memories", "input": input}
            ]
        })
    }

    #[test]
    fn reads_memories_out_of_the_forced_tool_call() {
        let body = tool_use_response(serde_json::json!({
            "memories": [{
                "content": "the user prefers pnpm over npm",
                "type": "semantic",
                "subject": "package manager",
                "confidence": 0.9,
                "supersedes_hint": null
            }]
        }));
        let got = parse_response(&body).unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].content, "the user prefers pnpm over npm");
        assert_eq!(got[0].kind, "semantic");
        assert_eq!(got[0].subject.as_deref(), Some("package manager"));
    }

    #[test]
    fn an_empty_extraction_is_a_valid_answer() {
        // Most batches are pure process and should yield nothing.
        let body = tool_use_response(serde_json::json!({"memories": []}));
        assert!(parse_response(&body).unwrap().is_empty());

        // A response with no tool call at all (refusal, cap) is also empty,
        // not an error to retry forever.
        let refusal = serde_json::json!({"stop_reason": "refusal", "content": []});
        assert!(parse_response(&refusal).unwrap().is_empty());
    }

    #[test]
    fn junk_from_the_model_is_dropped_not_stored() {
        let body = tool_use_response(serde_json::json!({
            "memories": [
                {"content": "", "type": "semantic", "subject": null, "confidence": 0.9, "supersedes_hint": null},
                {"content": "valid", "type": "vibes", "subject": null, "confidence": 0.9, "supersedes_hint": null},
                {"content": "kept", "type": "procedural", "subject": "  ", "confidence": 4.2, "supersedes_hint": null}
            ]
        }));
        let got = parse_response(&body).unwrap();
        assert_eq!(got.len(), 1, "empty content and unknown types are dropped");
        assert_eq!(got[0].content, "kept");
        assert_eq!(got[0].confidence, 1.0, "confidence is clamped, not trusted");
        assert!(got[0].subject.is_none(), "blank subjects become none");
    }

    #[test]
    fn the_request_forces_the_tool_and_pins_the_schema() {
        let a = Anthropic::new("k".into(), "claude-haiku-4-5".into());
        let body = a.request_body("user: hello");
        assert_eq!(body["tool_choice"]["type"], "tool");
        assert_eq!(body["tool_choice"]["name"], "record_memories");
        assert_eq!(body["tools"][0]["strict"], true);
        // Strict mode requires these two, or the API rejects the schema.
        assert_eq!(
            body["tools"][0]["input_schema"]["additionalProperties"],
            false
        );
        assert!(body["tools"][0]["input_schema"]["required"].is_array());
        assert_eq!(body["model"], "claude-haiku-4-5");
    }

    #[test]
    fn no_key_means_no_extractor_rather_than_a_broken_one() {
        // Detection reads the process environment, so only assert the
        // Missing arm, which is what a user without a key gets.
        assert!(Credentials::Missing.extractor().is_none());
    }
}
