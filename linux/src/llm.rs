// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

//! The language model behind the command bar and Explain (port of `LanguageModel.swift`):
//! Claude through the Anthropic API, or a local model served by Ollama. Both speak the same
//! small interface: one chat turn with tools, tool results, and a plain completion. Messages
//! are kept in each provider's own format, so the conversation goes back to it unchanged.
//! Every call blocks; the UI runs them through `background::blocking`.

use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};

use crate::claude;
use crate::http::{self, Endpoint};
use crate::settings::{AiProvider, Preferences};

#[derive(Clone, Debug, PartialEq)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub input: Value,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stop {
    Done,
    MaxTokens,
    Refusal,
}

/// One assistant turn. `message` is the provider's own assistant message, appended to the
/// conversation as it is (thinking blocks included).
#[derive(Clone, Debug, PartialEq)]
pub struct Turn {
    pub text: String,
    pub calls: Vec<ToolCall>,
    pub stop: Stop,
    pub message: Value,
}

/// Tools are described once, Anthropic style: `name`, `description`, `input_schema`.
pub trait Model: Send + Sync {
    /// Shown in progress and errors, e.g. "Claude" or "qwen3:8b (Ollama)".
    fn name(&self) -> String;
    /// Where requests go, for the privacy note: "Anthropic" or "your Ollama server (…)".
    fn destination(&self) -> String;
    fn user_message(&self, text: &str) -> Value {
        json!({"role": "user", "content": text})
    }
    fn chat(&self, system: &str, tools: &Value, messages: &[Value], effort: &str) -> Result<Turn, String>;
    /// The messages that answer `calls`, in order; `Err` texts are reported as tool errors.
    fn tool_results(&self, results: &[(ToolCall, Result<String, String>)]) -> Vec<Value>;
    /// A single answer without tools, for Explain.
    fn complete(&self, system: &str, prompt: &str) -> Result<String, String>;
}

/// The model chosen in Settings; `Err` says what to set up.
pub fn from_settings(prefs: &Preferences) -> Result<Arc<dyn Model>, String> {
    match prefs.ai_provider {
        AiProvider::Claude => claude::Client::from_settings()
            .map(|client| Arc::new(ClaudeModel { client }) as Arc<dyn Model>)
            .ok_or_else(|| "Add an Anthropic API key in Settings, or start stscp with ANTHROPIC_API_KEY set.".into()),
        AiProvider::Ollama => {
            let model = prefs.ollama_model.trim();
            if model.is_empty() {
                return Err("Choose an Ollama model in Settings.".into());
            }
            let endpoint = Endpoint::parse(&prefs.ollama_url)?;
            Ok(Arc::new(OllamaModel::new(endpoint, model)))
        }
    }
}

/// What the model answered to a one-tool request.
#[derive(Clone, Debug, PartialEq)]
pub enum ToolAnswer<T> {
    /// The tool input, checked.
    Value(T),
    /// The model replied in words instead.
    Message(String),
}

/// Asks for one call of the single tool in `tools`; `check` turns its input into a value or an
/// error that goes back to the model (at most three turns). Blocks; run it through
/// `background::blocking`.
pub fn call_tool<T>(
    model: &dyn Model,
    system: &str,
    tools: &Value,
    prompt: &str,
    effort: &str,
    mut check: impl FnMut(&Value) -> Result<T, String>,
) -> Result<ToolAnswer<T>, String> {
    let name = model.name();
    let tool_name = tools[0]["name"].as_str().unwrap_or_default().to_string();
    let mut messages = vec![model.user_message(prompt)];
    for _ in 0..3 {
        let turn = model.chat(system, tools, &messages, effort)?;
        if turn.stop == Stop::Refusal {
            return Err(format!("{name} declined this request."));
        }
        messages.push(turn.message.clone());
        if turn.calls.is_empty() {
            if turn.stop == Stop::MaxTokens {
                return Err(format!("{name}'s answer was cut off. Try a smaller folder or a shorter request."));
            }
            return Ok(ToolAnswer::Message(if turn.text.trim().is_empty() {
                format!("{name} did not answer.")
            } else {
                turn.text
            }));
        }
        let mut results: Vec<(ToolCall, Result<String, String>)> = Vec::new();
        for call in turn.calls {
            if call.name == tool_name {
                match check(&call.input) {
                    Ok(value) => return Ok(ToolAnswer::Value(value)),
                    Err(error) => results.push((call, Err(format!("{error} Fix it and call {tool_name} again.")))),
                }
            } else {
                let error = format!("Unknown tool {}.", call.name);
                results.push((call, Err(error)));
            }
        }
        messages.extend(model.tool_results(&results));
    }
    Err(format!("{name} could not give a valid answer. Try again or say it differently."))
}

// MARK: - Claude

pub struct ClaudeModel {
    pub client: Arc<claude::Client>,
}

impl Model for ClaudeModel {
    fn name(&self) -> String {
        "Claude".into()
    }

    fn destination(&self) -> String {
        "Anthropic".into()
    }

    fn chat(&self, system: &str, tools: &Value, messages: &[Value], effort: &str) -> Result<Turn, String> {
        let response = self.client.send(json!({
            "max_tokens": 16000,
            "system": system,
            "tools": tools,
            "tool_choice": {"type": "auto"},
            "output_config": {"effort": effort},
            "cache_control": {"type": "ephemeral"},
            "messages": messages,
        }))?;
        let content = response["content"].clone();
        let calls = content
            .as_array()
            .map(|blocks| {
                blocks
                    .iter()
                    .filter(|b| b["type"] == "tool_use")
                    .map(|b| ToolCall {
                        id: b["id"].as_str().unwrap_or_default().to_string(),
                        name: b["name"].as_str().unwrap_or_default().to_string(),
                        input: b["input"].clone(),
                    })
                    .collect()
            })
            .unwrap_or_default();
        let stop = match response["stop_reason"].as_str() {
            Some("refusal") => Stop::Refusal,
            Some("max_tokens") => Stop::MaxTokens,
            _ => Stop::Done,
        };
        Ok(Turn {
            text: claude::response_text(&response),
            calls,
            stop,
            message: json!({"role": "assistant", "content": content}),
        })
    }

    fn tool_results(&self, results: &[(ToolCall, Result<String, String>)]) -> Vec<Value> {
        let blocks: Vec<Value> = results
            .iter()
            .map(|(call, outcome)| match outcome {
                Ok(text) => json!({"type": "tool_result", "tool_use_id": call.id, "content": text}),
                Err(text) => json!({"type": "tool_result", "tool_use_id": call.id, "content": text, "is_error": true}),
            })
            .collect();
        // All results of one turn go back in a single user message.
        vec![json!({"role": "user", "content": blocks})]
    }

    fn complete(&self, system: &str, prompt: &str) -> Result<String, String> {
        let response = self.client.send(json!({
            "max_tokens": 16000,
            "system": system,
            "output_config": {"effort": "low"},
            "messages": [{"role": "user", "content": prompt}],
        }))?;
        if response["stop_reason"] == "refusal" {
            return Err("Claude declined to answer this question.".into());
        }
        Ok(claude::response_text(&response))
    }
}

// MARK: - Ollama

/// Sends `method path` with an optional JSON body; returns the status and body.
pub type OllamaTransport = Arc<dyn Fn(&str, &str, Option<&[u8]>) -> Result<(u16, Vec<u8>), String> + Send + Sync>;

pub struct OllamaModel {
    endpoint: Endpoint,
    model: String,
    transport: OllamaTransport,
}

/// Local models can be slow on a laptop, so a turn may take minutes.
const OLLAMA_TIMEOUT: Duration = Duration::from_secs(600);

fn ollama_transport(endpoint: Endpoint, timeout: Duration) -> OllamaTransport {
    Arc::new(move |method, path, body| http::request(&endpoint, method, path, &[], body, timeout))
}

impl OllamaModel {
    pub fn new(endpoint: Endpoint, model: &str) -> Self {
        let transport = ollama_transport(endpoint.clone(), OLLAMA_TIMEOUT);
        Self { endpoint, model: model.to_string(), transport }
    }

    #[cfg(test)]
    pub fn with_transport(model: &str, transport: OllamaTransport) -> Self {
        Self { endpoint: Endpoint::parse("http://localhost:11434").unwrap(), model: model.into(), transport }
    }

    fn post_chat(&self, body: Value) -> Result<Value, String> {
        let data = serde_json::to_vec(&body).map_err(|e| e.to_string())?;
        let (status, response) = (self.transport)("POST", "/api/chat", Some(&data))
            .map_err(|e| format!("Cannot reach Ollama at {}: {e}. Is it running (`ollama serve`)?", self.endpoint.url()))?;
        let value: Value = serde_json::from_slice(&response).unwrap_or(Value::Null);
        if status == 200 {
            return Ok(value);
        }
        let detail = value["error"].as_str().unwrap_or_default().to_string();
        Err(if status == 404 || detail.contains("not found") {
            format!("Ollama has no model “{}”. Install it with `ollama pull {}` or choose another in Settings.", self.model, self.model)
        } else if detail.contains("does not support tools") {
            format!("The model “{}” does not support tools, which the command bar needs. Choose one that does, such as qwen3 or llama3.1.", self.model)
        } else if detail.is_empty() {
            format!("Ollama returned HTTP {status}.")
        } else {
            format!("Ollama error ({status}): {detail}")
        })
    }
}

/// Ollama's tool format: `{"type": "function", "function": {name, description, parameters}}`.
fn ollama_tools(tools: &Value) -> Value {
    Value::Array(
        tools
            .as_array()
            .map(|list| {
                list.iter()
                    .map(|tool| {
                        json!({"type": "function", "function": {
                            "name": tool["name"],
                            "description": tool["description"],
                            "parameters": tool["input_schema"],
                        }})
                    })
                    .collect()
            })
            .unwrap_or_default(),
    )
}

impl Model for OllamaModel {
    fn name(&self) -> String {
        format!("{} (Ollama)", self.model)
    }

    fn destination(&self) -> String {
        format!("your Ollama server ({})", self.endpoint.url())
    }

    fn chat(&self, system: &str, tools: &Value, messages: &[Value], _effort: &str) -> Result<Turn, String> {
        let mut all = vec![json!({"role": "system", "content": system})];
        all.extend(messages.iter().cloned());
        let response = self.post_chat(json!({
            "model": self.model,
            "messages": all,
            "tools": ollama_tools(tools),
            "stream": false,
        }))?;
        let message = response["message"].clone();
        let calls = message["tool_calls"]
            .as_array()
            .map(|calls| {
                calls
                    .iter()
                    .enumerate()
                    .map(|(index, call)| {
                        let function = &call["function"];
                        // Arguments are an object; some models send a JSON string instead.
                        let input = match &function["arguments"] {
                            Value::String(text) => serde_json::from_str(text).unwrap_or(Value::Null),
                            other => other.clone(),
                        };
                        ToolCall {
                            id: call["id"].as_str().map(str::to_string).unwrap_or_else(|| format!("call_{index}")),
                            name: function["name"].as_str().unwrap_or_default().to_string(),
                            input,
                        }
                    })
                    .collect()
            })
            .unwrap_or_default();
        let stop = if response["done_reason"] == "length" { Stop::MaxTokens } else { Stop::Done };
        Ok(Turn {
            text: message["content"].as_str().unwrap_or_default().trim().to_string(),
            calls,
            stop,
            message: json!({
                "role": "assistant",
                "content": message["content"].as_str().unwrap_or_default(),
                "tool_calls": message["tool_calls"].as_array().cloned().unwrap_or_default(),
            }),
        })
    }

    fn tool_results(&self, results: &[(ToolCall, Result<String, String>)]) -> Vec<Value> {
        results
            .iter()
            .map(|(call, outcome)| {
                let content = match outcome {
                    Ok(text) => text.clone(),
                    Err(text) => format!("Error: {text}"),
                };
                json!({"role": "tool", "tool_name": call.name, "content": content})
            })
            .collect()
    }

    fn complete(&self, system: &str, prompt: &str) -> Result<String, String> {
        let response = self.post_chat(json!({
            "model": self.model,
            "messages": [{"role": "system", "content": system}, {"role": "user", "content": prompt}],
            "stream": false,
        }))?;
        Ok(response["message"]["content"].as_str().unwrap_or_default().trim().to_string())
    }
}

/// The models installed on an Ollama server (`GET /api/tags`), for Settings.
pub fn ollama_models(url: &str) -> Result<Vec<String>, String> {
    let endpoint = Endpoint::parse(url)?;
    let (status, body) = http::request(&endpoint, "GET", "/api/tags", &[], None, Duration::from_secs(10))
        .map_err(|e| format!("Cannot reach Ollama at {}: {e}", endpoint.url()))?;
    if status != 200 {
        return Err(format!("Ollama at {} returned HTTP {status}.", endpoint.url()));
    }
    let value: Value = serde_json::from_slice(&body).map_err(|_| "Unexpected answer from Ollama.".to_string())?;
    let mut names: Vec<String> = value["models"]
        .as_array()
        .map(|models| models.iter().filter_map(|m| m["name"].as_str().map(str::to_string)).collect())
        .unwrap_or_default();
    names.sort();
    Ok(names)
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::sync::Mutex;

    /// Answers each chat request with the next scripted Ollama message and records the bodies.
    pub fn scripted_ollama(messages: Vec<Value>) -> (Arc<dyn Model>, Arc<Mutex<Vec<Value>>>) {
        let requests = Arc::new(Mutex::new(Vec::new()));
        let messages = Arc::new(Mutex::new(messages));
        let model = {
            let requests = requests.clone();
            OllamaModel::with_transport(
                "qwen3:8b",
                Arc::new(move |method, path, body| {
                    assert_eq!((method, path), ("POST", "/api/chat"));
                    requests.lock().unwrap().push(serde_json::from_slice(body.unwrap()).unwrap());
                    let message = messages.lock().unwrap().remove(0);
                    Ok((200, json!({"message": message, "done": true, "done_reason": "stop"}).to_string().into_bytes()))
                }),
            )
        };
        (Arc::new(model), requests)
    }

    #[test]
    fn ollama_turns_convert_tools_calls_and_results() {
        let (model, requests) = scripted_ollama(vec![json!({
            "role": "assistant",
            "content": "",
            "tool_calls": [
                {"function": {"name": "list_directory", "arguments": {"side": "remote", "path": "/srv"}}},
                {"function": {"name": "find_files", "arguments": "{\"side\":\"local\",\"path\":\"~\"}"}}
            ]
        })]);
        let tools = json!([{"name": "list_directory", "description": "List", "input_schema": {"type": "object"}}]);
        let turn = model.chat("SYSTEM", &tools, &[model.user_message("hi")], "medium").unwrap();
        assert_eq!(turn.calls.len(), 2);
        assert_eq!(turn.calls[0].input["path"], "/srv");
        assert_eq!(turn.calls[1].input["side"], "local");
        assert_eq!(turn.calls[1].id, "call_1");
        assert_eq!(turn.stop, Stop::Done);
        assert_eq!(turn.message["tool_calls"].as_array().unwrap().len(), 2);

        let sent = requests.lock().unwrap()[0].clone();
        assert_eq!(sent["model"], "qwen3:8b");
        assert_eq!(sent["stream"], false);
        assert_eq!(sent["messages"][0], json!({"role": "system", "content": "SYSTEM"}));
        assert_eq!(sent["messages"][1]["content"], "hi");
        assert_eq!(sent["tools"][0]["function"]["parameters"], json!({"type": "object"}));

        let results = model.tool_results(&[(turn.calls[0].clone(), Ok("ok".into())), (turn.calls[1].clone(), Err("bad".into()))]);
        assert_eq!(results[0], json!({"role": "tool", "tool_name": "list_directory", "content": "ok"}));
        assert_eq!(results[1]["content"], "Error: bad");
    }

    #[test]
    fn ollama_errors_say_what_to_do() {
        let reply = |status: u16, body: &'static str| -> OllamaTransport {
            Arc::new(move |_, _, _| Ok((status, body.as_bytes().to_vec())))
        };
        let missing = OllamaModel::with_transport("qwen9", reply(404, r#"{"error":"model 'qwen9' not found"}"#));
        assert!(missing.complete("s", "p").unwrap_err().contains("ollama pull qwen9"));
        let no_tools = OllamaModel::with_transport("gemma", reply(400, r#"{"error":"registry.ollama.ai/library/gemma does not support tools"}"#));
        assert!(no_tools.chat("s", &json!([]), &[], "low").unwrap_err().contains("does not support tools"));
        let offline = OllamaModel::with_transport("qwen3", Arc::new(|_, _, _| Err("Connection refused".into())));
        assert!(offline.complete("s", "p").unwrap_err().contains("ollama serve"));
        let answer = OllamaModel::with_transport("qwen3", reply(200, r#"{"message":{"role":"assistant","content":" Przyczyna "}}"#));
        assert_eq!(answer.complete("s", "p").unwrap(), "Przyczyna");
    }

    #[test]
    fn settings_choose_the_provider() {
        let mut prefs = Preferences { ai_provider: AiProvider::Ollama, ..Preferences::default() };
        assert!(from_settings(&prefs).err().unwrap().contains("Choose an Ollama model"));
        prefs.ollama_model = "qwen3:8b".into();
        assert_eq!(from_settings(&prefs).unwrap().name(), "qwen3:8b (Ollama)");
        prefs.ollama_url = "ftp://nope".into();
        assert!(from_settings(&prefs).is_err());
    }
}
