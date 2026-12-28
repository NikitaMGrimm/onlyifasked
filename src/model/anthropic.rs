use async_trait::async_trait;
use base64::prelude::{BASE64_STANDARD, Engine as _};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{Http, Model, Part, Request, Response, ToolCall, Turn, Usage};
use crate::ports::{PortError, PortResult};

pub(super) struct Anthropic(pub Http);

#[async_trait]
impl Model for Anthropic {
    async fn call(&self, request: &Request) -> PortResult<Response> {
        let mut body = json!({
            "model":self.0.model,"system":request.system,"max_tokens":request.max_tokens,
            "messages":messages(&self.0, &request.turns)?
        });
        if !request.tools.is_empty() {
            // Every agent run starts with the same tools and rules, and every
            // step repeats the ones before it. Cached reads cost a fraction.
            body["system"] = json!([{
                "type":"text","text":request.system,
                "cache_control":{"type":"ephemeral","ttl":"1h"}
            }]);
            body["cache_control"] = json!({"type":"ephemeral"});
            body["tools"] = request.tools.iter().map(|tool| json!({
                "name":tool.name,"description":tool.description,"input_schema":tool.parameters
            })).collect();
        }
        if let Some(schema) = &request.json_schema {
            body["output_config"] = json!({"format":{"type":"json_schema","schema":schema}});
        }
        let message: Message = self.0.post(body).await?;
        message.parse(&self.0)
    }
}

fn messages(http: &Http, turns: &[Turn]) -> PortResult<Vec<Value>> {
    let mut messages = Vec::new();
    let mut turns = turns.iter().peekable();
    while let Some(turn) = turns.next() {
        let (role, content) = match turn {
            Turn::Replay(state) => {
                messages.push(http.replay(state)?);
                continue;
            }
            Turn::User(parts) => ("user", parts.iter().map(input).collect()),
            Turn::Assistant { text, calls } => {
                let mut blocks = Vec::new();
                if !text.is_empty() {
                    blocks.push(json!({"type":"text","text":text}));
                }
                blocks.extend(calls.iter().map(|call| {
                    json!({
                        "type":"tool_use","id":call.id,"name":call.name,"input":call.arguments
                    })
                }));
                ("assistant", blocks)
            }
            Turn::ToolResult { id, content } => {
                // All results for one assistant turn belong in one user turn.
                let mut blocks = vec![tool_result(id, content)];
                while let Some(Turn::ToolResult { id, content }) = turns.peek() {
                    blocks.push(tool_result(id, content));
                    turns.next();
                }
                ("user", blocks)
            }
        };
        messages.push(json!({"role":role,"content":content}));
    }
    Ok(messages)
}

fn input(part: &Part) -> Value {
    match part {
        Part::Text(text) => json!({"type":"text","text":text}),
        Part::Image { media_type, data } => json!({
            "type":"image",
            "source":{"type":"base64","media_type":media_type,"data":BASE64_STANDARD.encode(data)}
        }),
    }
}

fn tool_result(id: &str, content: &str) -> Value {
    json!({"type":"tool_result","tool_use_id":id,"content":content})
}

#[derive(Deserialize)]
struct Message {
    role: String,
    content: Vec<Value>,
    stop_reason: String,
    usage: Option<Usage>,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Block {
    Thinking,
    RedactedThinking,
    Text {
        text: String,
    },
    ToolUse {
        id: String,
        name: String,
        input: Value,
    },
}

impl Message {
    fn parse(self, http: &Http) -> PortResult<Response> {
        if self.role != "assistant" || !matches!(self.stop_reason.as_str(), "end_turn" | "tool_use")
        {
            return Err(PortError::Invalid);
        }
        let mut response = Response {
            usage: self.usage.unwrap_or_default(),
            ..Response::default()
        };
        for block in &self.content {
            match Block::deserialize(block).map_err(|_| PortError::Invalid)? {
                Block::Thinking | Block::RedactedThinking => {}
                Block::Text { text } => {
                    if !response.text.is_empty() {
                        response.text.push('\n');
                    }
                    response.text.push_str(&text);
                }
                Block::ToolUse { id, name, input } => response.calls.push(ToolCall {
                    id,
                    name,
                    arguments: input,
                }),
            }
        }
        if !response.calls.is_empty() {
            // A tool loop must replay every original block, in order, including signatures.
            response.continuation =
                Some(http.remember(json!({"role":"assistant","content":self.content})));
        }
        response.validate(self.stop_reason == "tool_use")
    }
}
