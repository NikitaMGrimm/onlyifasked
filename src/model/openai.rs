use async_trait::async_trait;
use base64::prelude::{BASE64_STANDARD, Engine as _};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{Http, Model, Part, Request, Response, ToolCall, Turn, Usage};
use crate::ports::{PortError, PortResult};

pub(super) struct OpenAi(pub Http);

pub(super) fn effort(model: &str) -> Option<&'static str> {
    match model {
        "gpt-6-luna" => Some("none"),
        "gpt-6.2-sol" => Some("low"),
        _ => None,
    }
}

#[async_trait]
impl Model for OpenAi {
    async fn call(&self, request: &Request) -> PortResult<Response> {
        let mut messages = vec![json!({"role":"system","content":request.system})];
        for turn in &request.turns {
            messages.push(message(&self.0, turn)?);
        }
        let mut body = json!({"model":self.0.model,"messages":messages});
        // Older compatible servers only recognize max_tokens. OpenAI's
        // reasoning models reject it.
        if self.0.url.host_str() == Some("api.openai.com") {
            if let Some(effort) = effort(&self.0.model) {
                body["reasoning_effort"] = effort.into();
            }
            body["max_completion_tokens"] = request.max_tokens.into();
        } else {
            // Local servers can reject a large budget before generating a token.
            let cap = if request.json_schema.is_some() {
                512
            } else {
                4096
            };
            body["max_tokens"] = request.max_tokens.min(cap).into();
        }
        if !request.tools.is_empty() {
            body["tools"] = request.tools.iter().map(|tool| json!({
                "type":"function", "function":{
                    "name":tool.name,"description":tool.description,"parameters":tool.parameters
                }
            })).collect();
        }
        if let Some(schema) = &request.json_schema {
            body["response_format"] = json!({
                "type":"json_schema","json_schema":{"name":"result","strict":true,"schema":schema}
            });
        }
        let completion: Completion = self.0.post(body).await?;
        completion.parse(&self.0)
    }
}

// Some routers reject a schema before dispatch (404 when no provider
// supports it). Keep the schema in the system message even in plain mode.
pub(super) fn relax_format(body: &mut Value) -> bool {
    match body["response_format"]["type"].as_str() {
        Some("json_schema") => {
            let schema = &body["response_format"]["json_schema"]["schema"];
            let system = body["messages"][0]["content"].as_str().unwrap_or_default();
            body["messages"][0]["content"] =
                format!("{system}\nReturn only JSON matching this schema: {schema}").into();
            body["response_format"] = json!({"type":"json_object"});
        }
        Some("json_object") => {
            body.as_object_mut().unwrap().remove("response_format");
        }
        _ => return false,
    }
    true
}

fn message(http: &Http, turn: &Turn) -> PortResult<Value> {
    Ok(match turn {
        Turn::Replay(state) => http.replay(state)?,
        Turn::User(parts) => {
            let content = match parts.as_slice() {
                [Part::Text(text)] => json!(text),
                _ => parts
                    .iter()
                    .map(|part| match part {
                        Part::Text(text) => json!({"type":"text","text":text}),
                        Part::Image { media_type, data } => {
                            let url = format!(
                                "data:{media_type};base64,{}",
                                BASE64_STANDARD.encode(data)
                            );
                            json!({"type":"image_url","image_url":{"url":url}})
                        }
                    })
                    .collect(),
            };
            json!({"role":"user","content":content})
        }
        Turn::Assistant { text, calls } => {
            let mut message = json!({"role":"assistant","content":text});
            if !calls.is_empty() {
                message["tool_calls"] = calls
                    .iter()
                    .map(|call| {
                        json!({
                            "id":call.id,"type":"function",
                            "function":{"name":call.name,"arguments":call.arguments.to_string()}
                        })
                    })
                    .collect();
            }
            message
        }
        Turn::ToolResult { id, content } => {
            json!({"role":"tool","tool_call_id":id,"content":content})
        }
    })
}

#[derive(Deserialize)]
struct Completion {
    choices: [Choice; 1],
    usage: Option<Usage>,
}

#[derive(Deserialize)]
struct Choice {
    finish_reason: String,
    message: Value,
}

#[derive(Deserialize)]
struct Message {
    role: String,
    content: Option<String>,
    refusal: Option<String>,
    tool_calls: Option<Vec<Call>>,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Call {
    Function { id: String, function: Function },
}

#[derive(Deserialize)]
struct Function {
    name: String,
    arguments: String,
}

impl Completion {
    fn parse(self, http: &Http) -> PortResult<Response> {
        let [choice] = self.choices;
        let finish_reason = choice.finish_reason;
        if !choice.message.is_object() {
            return Err(PortError::Invalid);
        }
        let message = Message::deserialize(&choice.message).map_err(|_| PortError::Invalid)?;
        if message.role != "assistant"
            || message.refusal.is_some()
            || !matches!(finish_reason.as_str(), "stop" | "tool_calls")
        {
            return Err(PortError::Invalid);
        }
        let mut response = Response {
            text: message.content.unwrap_or_default(),
            usage: self.usage.unwrap_or_default(),
            ..Response::default()
        };
        for Call::Function { id, function } in message.tool_calls.unwrap_or_default() {
            response.calls.push(ToolCall {
                id,
                name: function.name,
                // Keep the call ID even if the model produced broken JSON.
                // The agent rejects non-objects and returns a tool error.
                arguments: serde_json::from_str(&function.arguments).unwrap_or(Value::Null),
            });
        }
        // OpenRouter can attach signed reasoning to the assistant message.
        if !response.calls.is_empty()
            && (choice.message["reasoning_details"].is_array()
                || response.calls.iter().any(|c| !c.arguments.is_object()))
        {
            response.continuation = Some(http.remember(choice.message));
        }
        // Some compatible servers report "stop" for tool calls too.
        let expects_calls = finish_reason == "tool_calls" || !response.calls.is_empty();
        response.validate(expects_calls)
    }
}
