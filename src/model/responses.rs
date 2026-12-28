//! Stateless Responses API. Keep encrypted reasoning in the same conversation
//! as its function calls. Only text and validated calls cross the model port.
use async_trait::async_trait;
use base64::prelude::{BASE64_STANDARD, Engine as _};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{Http, Model, Part, Request, Response, ToolCall, Turn, Usage};
use crate::ports::{PortError, PortResult};

pub(super) struct Responses(pub Http);

#[async_trait]
impl Model for Responses {
    async fn call(&self, request: &Request) -> PortResult<Response> {
        let mut body = json!({
            "model":self.0.model,
            "instructions":request.system,
            "input":input(&self.0, &request.turns)?,
            "max_output_tokens":request.max_tokens,
            "store":false,
            "include":["reasoning.encrypted_content"]
        });
        if let Some(effort) = super::openai::effort(&self.0.model) {
            body["reasoning"] = json!({"effort":effort});
        }
        if !request.tools.is_empty() {
            // finish has optional fields. Strict mode would make all of them mandatory.
            body["tools"] = request
                .tools
                .iter()
                .map(|tool| {
                    json!({
                        "type":"function", "name":tool.name,"description":tool.description,
                        "parameters":tool.parameters,"strict":false
                    })
                })
                .collect();
        }
        if let Some(schema) = &request.json_schema {
            body["text"] = json!({"format":{
                "type":"json_schema","name":"result","strict":true,"schema":schema
            }});
        }
        let reply: Reply = self.0.post(body).await?;
        reply.parse(&self.0)
    }
}

fn input(http: &Http, turns: &[Turn]) -> PortResult<Vec<Value>> {
    let mut items = Vec::new();
    for turn in turns {
        match turn {
            Turn::User(parts) => {
                let content = parts
                    .iter()
                    .map(|part| match part {
                        Part::Text(text) => json!({"type":"input_text","text":text}),
                        Part::Image { media_type, data } => {
                            let url = format!(
                                "data:{media_type};base64,{}",
                                BASE64_STANDARD.encode(data)
                            );
                            json!({"type":"input_image","image_url":url})
                        }
                    })
                    .collect::<Vec<_>>();
                items.push(json!({"role":"user","content":content}));
            }
            Turn::Replay(state) => {
                let Value::Array(output) = http.replay(state)? else {
                    return Err(PortError::Invalid);
                };
                items.extend(output);
            }
            Turn::Assistant { text, calls } => {
                if !text.is_empty() {
                    items.push(json!({"role":"assistant","content":text}));
                }
                items.extend(calls.iter().map(|call| {
                    json!({
                        "type":"function_call","call_id":call.id,
                        "name":call.name,"arguments":call.arguments.to_string()
                    })
                }));
            }
            Turn::ToolResult { id, content } => {
                items.push(json!({"type":"function_call_output","call_id":id,"output":content}));
            }
        }
    }
    Ok(items)
}

#[derive(Deserialize)]
struct Reply {
    status: String,
    error: Option<Value>,
    incomplete_details: Option<Value>,
    output: Vec<Value>,
    usage: Option<Usage>,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Item {
    Reasoning {
        encrypted_content: String,
    },
    Message {
        role: String,
        phase: Option<String>,
        content: Vec<Text>,
    },
    FunctionCall {
        call_id: String,
        name: String,
        arguments: String,
    },
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Text {
    OutputText { text: String },
}

impl Reply {
    fn parse(self, http: &Http) -> PortResult<Response> {
        if self.status != "completed" || self.error.is_some() || self.incomplete_details.is_some() {
            return Err(PortError::Invalid);
        }
        let mut response = Response {
            usage: self.usage.unwrap_or_default(),
            ..Response::default()
        };
        for raw in &self.output {
            if !raw["status"].is_null() && raw["status"] != "completed" {
                return Err(PortError::Invalid);
            }
            match Item::deserialize(raw).map_err(|_| PortError::Invalid)? {
                Item::Reasoning { encrypted_content } if !encrypted_content.is_empty() => {}
                Item::Message {
                    role,
                    phase,
                    content,
                } if role == "assistant" && !content.is_empty() => {
                    match phase.as_deref() {
                        Some("commentary") => continue,
                        Some("final_answer") | None => {}
                        _ => return Err(PortError::Invalid),
                    }
                    for Text::OutputText { text } in content {
                        if !response.text.is_empty() {
                            response.text.push('\n');
                        }
                        response.text.push_str(&text);
                    }
                }
                Item::FunctionCall {
                    call_id,
                    name,
                    arguments,
                } => {
                    let arguments: Value =
                        serde_json::from_str(&arguments).map_err(|_| PortError::Invalid)?;
                    if !arguments.is_object() {
                        return Err(PortError::Invalid);
                    }
                    response.calls.push(ToolCall {
                        id: call_id,
                        name,
                        arguments,
                    });
                }
                _ => return Err(PortError::Invalid),
            }
        }
        let calls = !response.calls.is_empty();
        response.continuation = Some(http.remember(Value::Array(self.output)));
        response.validate(calls)
    }
}
