//! Provider-independent conversations. Model output, including tool arguments,
//! is untrusted. Callers validate it before acting on it.
mod anthropic;
mod http;
mod openai;
mod responses;
mod typesafe;
mod webhook;

use std::sync::Arc;

use async_trait::async_trait;
use http::Http;
pub(crate) use http::base_url;
use serde::Deserialize;
use serde_json::Value;

use crate::config::{FilterConfig, OpenAiApi, Provider, Secret};
use crate::filter::{Chat, Classifier};
use crate::ports::{PortError, PortResult};

#[async_trait]
pub trait Model: Send + Sync {
    /// Complete one turn. The caller owns the history across tool calls.
    async fn call(&self, request: &Request) -> PortResult<Response>;
}

#[derive(Clone, Default)]
pub struct Request {
    pub system: String,
    pub turns: Vec<Turn>,
    pub tools: Vec<Tool>,
    pub max_tokens: u32,
    /// JSON Schema for a structured text response. Validate the returned text
    /// even on servers that advertise schema support.
    pub json_schema: Option<Value>,
}

#[derive(Clone)]
pub enum Turn {
    User(Vec<Part>),
    Assistant {
        text: String,
        calls: Vec<ToolCall>,
    },
    /// An assistant response containing provider-specific signed blocks.
    Replay(Continuation),
    /// One result per call, identified by the original tool call id.
    ToolResult {
        id: String,
        content: String,
    },
}

#[derive(Clone)]
pub enum Part {
    Text(String),
    /// Raw image bytes, never a URL supplied by a message.
    Image {
        media_type: String,
        data: Vec<u8>,
    },
}

#[derive(Clone)]
pub struct Tool {
    pub name: String,
    pub description: String,
    /// JSON Schema for the argument object.
    pub parameters: Value,
}

#[derive(Clone)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: Value,
}

/// In-memory only. Can be sent back only through the originating client.
#[derive(Clone)]
pub struct Continuation {
    client: Arc<()>,
    message: Arc<Value>,
}

#[derive(Default)]
pub struct Response {
    pub text: String,
    pub calls: Vec<ToolCall>,
    pub usage: Usage,
    pub continuation: Option<Continuation>,
}

impl Response {
    /// Append this turn before sending tool results. The provider may require
    /// signed content beyond the visible text and calls.
    pub fn assistant_turn(&self) -> Turn {
        if let Some(state) = &self.continuation {
            return Turn::Replay(state.clone());
        }
        Turn::Assistant {
            text: self.text.clone(),
            calls: self.calls.clone(),
        }
    }
}

/// Counts are zero when the server does not report usage.
#[derive(Clone, Copy, Default, Deserialize)]
pub struct Usage {
    #[serde(alias = "prompt_tokens")]
    pub input_tokens: u64,
    #[serde(alias = "completion_tokens")]
    pub output_tokens: u64,
}

/// A bare server URL uses /v1. A custom path is the full API prefix, e.g. /api/v1.
pub fn new(
    provider: Provider,
    model: &str,
    base_url: Option<&str>,
    api: Option<OpenAiApi>,
    secret: &Secret,
) -> anyhow::Result<Box<dyn Model>> {
    Ok(match provider {
        Provider::OpenAi => {
            let url = base_url.unwrap_or("https://api.openai.com");
            let client = |route| Http::endpoint(model, url, Some(route), Some(secret), false);
            match openai_api(url, api)? {
                OpenAiApi::Responses => Box::new(responses::Responses(client("responses")?)),
                OpenAiApi::Chat => Box::new(openai::OpenAi(client("chat/completions")?)),
            }
        }
        Provider::Anthropic => Box::new(anthropic::Anthropic(Http::endpoint(
            model,
            base_url.unwrap_or("https://api.anthropic.com"),
            Some("messages"),
            Some(secret),
            true,
        )?)),
    })
}

fn openai_api(url: &str, api: Option<OpenAiApi>) -> anyhow::Result<OpenAiApi> {
    let official = base_url(url)?.host_str() == Some("api.openai.com");
    Ok(api.unwrap_or(if official {
        OpenAiApi::Responses
    } else {
        OpenAiApi::Chat
    }))
}

#[test]
fn openai_uses_responses_only_on_the_official_host_unless_overridden() {
    use OpenAiApi::{Chat, Responses};
    let official = "https://api.openai.com/v1";
    let proxy = "https://api.openai.com.example";
    assert_eq!(openai_api(official, None).unwrap(), Responses);
    assert_eq!(openai_api(proxy, None).unwrap(), Chat);
    assert_eq!(openai_api(official, Some(Chat)).unwrap(), Chat);
    assert_eq!(openai_api(proxy, Some(Responses)).unwrap(), Responses);
}

type Factory = fn(&FilterConfig, Option<&Secret>) -> anyhow::Result<Box<dyn Classifier>>;

pub(crate) fn classifier(name: &str) -> anyhow::Result<Factory> {
    Ok(match name {
        "openai" => |config, key| chat(Provider::OpenAi, config, key),
        "anthropic" => |config, key| chat(Provider::Anthropic, config, key),
        "typesafe" => typesafe::new,
        "http" => webhook::new,
        _ => anyhow::bail!("unknown filter.provider"),
    })
}

fn chat(
    provider: Provider,
    config: &FilterConfig,
    key: Option<&Secret>,
) -> anyhow::Result<Box<dyn Classifier>> {
    let key = key.ok_or_else(|| anyhow::anyhow!("set filter.api_key_env"))?;
    Ok(Box::new(Chat(new(
        provider,
        &config.model,
        config.base_url.as_deref(),
        config.api,
        key,
    )?)))
}

impl Response {
    fn validate(self, expects_calls: bool) -> PortResult<Self> {
        let has_calls = !self.calls.is_empty();
        if has_calls != expects_calls || (!has_calls && self.text.trim().is_empty()) {
            return Err(PortError::Invalid);
        }
        let mut ids = std::collections::HashSet::new();
        for call in &self.calls {
            if call.id.trim().is_empty() || call.name.trim().is_empty() || !ids.insert(&call.id) {
                return Err(PortError::Invalid);
            }
        }
        Ok(self)
    }
}
