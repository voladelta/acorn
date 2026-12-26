//! Stateless OpenAI-compatible Responses API (default: DeepSeek).
//! Acorn keeps the conversation and replays the model's output items
//! (including reasoning items and function calls) across tool calls.

use super::{Ask, Out, Spec};
use crate::{Img, Kind, price::Usage};
use serde_json::{Value, json};
use std::{collections::BTreeMap, time::Duration};

pub const CONTEXT_TOKENS: u64 = 1_000_000;
pub const MAX_OUTPUT_TOKENS: u64 = 65_536;
pub const LEAST_OUTPUT_TOKENS: u64 = 32_768;
pub const IDLE: Duration = Duration::from_mins(20);

pub enum Item {
  User { parts: Vec<String>, imgs: Vec<Img> },
  Turn(Vec<Value>),
  Said(String),
  Back(Vec<(String, String, Out)>),
}

pub struct Use {
  pub id: String,
  pub name: String,
  pub input: Value,
}

pub struct Entry {
  pub kind: Kind,
  pub text: String,
  pub of: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Halt {
  Done,
  Tools,
  Busy,
  Down,
  Capped,
  Lost,
  Fail,
}

pub struct Step {
  pub out: Vec<Value>,
  pub uses: Vec<Use>,
  pub entries: Vec<Entry>,
  pub halt: Halt,
  pub why: String,
}

pub fn body(ask: &Ask, items: &[Item], tools: &[Spec], room: u64) -> Value {
  let mut body = json!({
    "model": ask.model.name(),
    "stream": true,
    "store": false,
    "reasoning": { "effort": ask.effort.as_str() },
    "max_output_tokens": room,
    "input": items.iter().flat_map(input).collect::<Vec<_>>()
  });
  if !ask.system.is_empty() {
    body["instructions"] = Value::String(ask.system.clone());
  }
  if let Some(user) = ask
    .user
    .as_deref()
    .filter(|u| !u.is_empty() && u.is_ascii() && u.len() <= 512)
  {
    body["user"] = Value::String(user.to_string());
  }
  if !tools.is_empty() {
    body["tools"] = Value::Array(
      tools
        .iter()
        .map(|t| {
          json!({
            "type": "function",
            "name": t.name,
            "description": t.info,
            "parameters": t.schema
          })
        })
        .collect(),
    );
  }
  body
}

pub fn input_text(s: &str) -> Value {
  json!({"type": "input_text", "text": s})
}

pub fn input_image(img: &Img) -> Value {
  json!({
    "type": "input_image",
    "image_url": format!("data:{};base64,{}", img.mime, img.data)
  })
}

pub fn input_file(filename: &str, mime: &str, data: &str) -> Value {
  json!({
    "type": "input_file",
    "filename": filename,
    "file_data": format!("data:{mime};base64,{data}")
  })
}

fn input(item: &Item) -> Vec<Value> {
  match item {
    Item::User { parts, imgs } => {
      let mut content: Vec<Value> = parts.iter().map(|s| input_text(s)).collect();
      content.extend(imgs.iter().map(input_image));
      if content.is_empty() {
        content.push(input_text("Continue."));
      }
      vec![json!({"type": "message", "role": "user", "content": content})]
    }
    Item::Turn(out) => out.clone(),
    Item::Said(s) => vec![json!({
      "type": "message",
      "role": "assistant",
      "content": [{"type": "output_text", "text": s}]
    })],
    Item::Back(backs) => backs
      .iter()
      .map(|(id, _name, out)| {
        let output = if out.imgs.is_empty() {
          Value::String(out.text.clone())
        } else {
          let mut parts = Vec::new();
          if !out.text.is_empty() {
            parts.push(input_text(&out.text));
          }
          parts.extend(out.imgs.iter().map(input_image));
          Value::Array(parts)
        };
        json!({"type": "function_call_output", "call_id": id, "output": output})
      })
      .collect(),
  }
}

pub fn veil(body: &mut Value, secrets: &[String]) {
  if secrets.is_empty() {
    return;
  }
  veil_in(&mut body["instructions"], secrets, true);
  veil_in(&mut body["input"], secrets, false);
}

fn veil_in(v: &mut Value, secrets: &[String], free: bool) {
  const SHAPE: &[&str] = &[
    "type",
    "role",
    "id",
    "call_id",
    "name",
    "status",
    "detail",
    "signature",
    "encrypted_content",
    "image_url",
    "file_id",
    "filename",
    "file_data",
  ];
  match v {
    Value::String(s) => {
      if s.starts_with(['{', '['])
        && let Ok(mut inner) = serde_json::from_str::<Value>(s)
      {
        let was = inner.clone();
        veil_in(&mut inner, secrets, true);
        if inner != was {
          *s = inner.to_string();
        }
      }
      super::veil(s, secrets);
    }
    Value::Array(a) => a.iter_mut().for_each(|v| veil_in(v, secrets, free)),
    Value::Object(o) => {
      for (key, value) in o {
        if free || !SHAPE.contains(&key.as_str()) {
          veil_in(value, secrets, free || key == "arguments");
        }
      }
    }
    _ => {}
  }
}

pub fn usage(value: &Value) -> Usage {
  let total_in = value["input_tokens"].as_u64().unwrap_or(0);
  let read = value["input_tokens_details"]["cached_tokens"].as_u64().unwrap_or(0);
  Usage {
    input: total_in.saturating_sub(read),
    write: 0,
    read,
    output: value["output_tokens"].as_u64().unwrap_or(0),
  }
}

pub fn output_text(item: &Value) -> impl Iterator<Item = &str> {
  item["content"]
    .as_array()
    .into_iter()
    .flatten()
    .filter(|part| matches!(part["type"].as_str(), Some("output_text" | "text")))
    .filter_map(|part| part["text"].as_str())
}

fn reasoning_text(item: &Value) -> Vec<&str> {
  let mut texts: Vec<&str> = item["content"]
    .as_array()
    .into_iter()
    .flatten()
    .filter(|part| matches!(part["type"].as_str(), Some("reasoning_text" | "text") | None))
    .filter_map(|part| part["text"].as_str())
    .collect();
  if texts.is_empty() {
    texts = item["summary"]
      .as_array()
      .into_iter()
      .flatten()
      .filter(|part| matches!(part["type"].as_str(), Some("summary_text" | "text") | None))
      .filter_map(|part| part["text"].as_str())
      .collect();
  }
  texts
}

enum Body {
  Output(String),
  Thought(String),
  Call { named: bool, args: String },
  Other,
}

struct Building {
  item: Value,
  body: Body,
  closed: bool,
}

impl Building {
  fn new(item: Value, on: &mut impl FnMut(Kind, &str, bool)) -> Self {
    let body = match item["type"].as_str() {
      Some("message") => {
        let mut text = String::new();
        for part in output_text(&item) {
          if !part.is_empty() {
            on(Kind::Acorn, part, text.is_empty());
            text.push_str(part);
          }
        }
        Body::Output(text)
      }
      Some("reasoning") => {
        let mut thought = String::new();
        for part in reasoning_text(&item) {
          if !part.is_empty() {
            on(Kind::Mind, part, thought.is_empty());
            thought.push_str(part);
          }
        }
        Body::Thought(thought)
      }
      Some("function_call") => {
        let named = if let Some(name) = item["name"].as_str().filter(|s| !s.is_empty()) {
          on(Kind::Tool, &format!("{name} "), true);
          true
        } else {
          false
        };
        let mut args = String::new();
        match &item["arguments"] {
          Value::String(s) if !s.is_empty() => {
            args.push_str(s);
            on(Kind::Tool, s, !named);
          }
          Value::Object(map) if !map.is_empty() => {
            let s = item["arguments"].to_string();
            args.push_str(&s);
            on(Kind::Tool, &s, !named);
          }
          _ => {}
        }
        Body::Call { named, args }
      }
      _ => Body::Other,
    };
    Building {
      item,
      body,
      closed: false,
    }
  }

  fn push_output(&mut self, text: &str, on: &mut impl FnMut(Kind, &str, bool)) {
    if text.is_empty() {
      return;
    }
    if let Body::Output(buf) = &mut self.body {
      on(Kind::Acorn, text, buf.is_empty());
      buf.push_str(text);
    }
  }

  fn push_thought(&mut self, text: &str, on: &mut impl FnMut(Kind, &str, bool)) {
    if text.is_empty() {
      return;
    }
    if let Body::Thought(buf) = &mut self.body {
      on(Kind::Mind, text, buf.is_empty());
      buf.push_str(text);
    }
  }

  fn push_args(&mut self, delta: &str, on: &mut impl FnMut(Kind, &str, bool)) {
    if delta.is_empty() {
      return;
    }
    if let Body::Call { named, args } = &mut self.body {
      on(Kind::Tool, delta, !*named && args.is_empty());
      args.push_str(delta);
    }
  }

  fn done_item(&mut self, item: Value, on: &mut impl FnMut(Kind, &str, bool)) {
    self.closed = true;
    match item["type"].as_str() {
      Some("message") => {
        if let Body::Output(buf) = &mut self.body
          && buf.is_empty()
        {
          for part in output_text(&item) {
            if !part.is_empty() {
              on(Kind::Acorn, part, buf.is_empty());
              buf.push_str(part);
            }
          }
        }
      }
      Some("reasoning") => {
        if let Body::Thought(buf) = &mut self.body
          && buf.is_empty()
        {
          for part in reasoning_text(&item) {
            if !part.is_empty() {
              on(Kind::Mind, part, buf.is_empty());
              buf.push_str(part);
            }
          }
        }
      }
      Some("function_call") => {
        if let Body::Call { named, args } = &mut self.body {
          if !*named
            && let Some(name) = item["name"].as_str().filter(|s| !s.is_empty())
          {
            on(Kind::Tool, &format!("{name} "), true);
            *named = true;
          }
          if args.is_empty() {
            match &item["arguments"] {
              Value::String(s) if !s.is_empty() => {
                on(Kind::Tool, s, !*named);
                args.push_str(s);
              }
              Value::Object(map) if !map.is_empty() => {
                let s = item["arguments"].to_string();
                on(Kind::Tool, &s, !*named);
                args.push_str(&s);
              }
              _ => {}
            }
          }
        }
      }
      _ => {}
    }
    self.item = item;
  }

  fn finish(mut self) -> Value {
    match self.body {
      Body::Output(text) if !text.is_empty() && output_text(&self.item).next().is_none() => {
        self.item["content"] = json!([{"type": "output_text", "text": text}]);
      }
      Body::Thought(text) if !text.is_empty() && reasoning_text(&self.item).is_empty() => {
        self.item["content"] = json!([{"type": "reasoning_text", "text": text}]);
      }
      Body::Call { args, .. }
        if !args.is_empty() && self.item["arguments"].as_str().is_none_or(str::is_empty) =>
      {
        self.item["arguments"] = Value::String(args);
      }
      _ => {}
    }
    self.item
  }
}

#[derive(Default)]
pub struct Got {
  items: BTreeMap<u64, Building>,
  terminal: Option<Value>,
  pub usage: Option<Usage>,
}

impl Got {
  pub fn begun(ev: &Value) -> bool {
    matches!(
      ev["type"].as_str(),
      Some("response.created" | "response.in_progress" | "response.output_item.added")
    )
  }

  /// Processes one SSE event; returns true on a terminal event.
  pub fn read(&mut self, ev: &Value, on: &mut impl FnMut(Kind, &str, bool)) -> bool {
    let Some(kind) = ev["type"].as_str() else {
      return false;
    };
    match kind {
      "response.completed" | "response.incomplete" | "response.failed" => {
        self.terminal = Some(ev.clone());
        self.usage = ev["response"]["usage"]
          .as_object()
          .map(|_| usage(&ev["response"]["usage"]));
        true
      }
      "error" => {
        self.terminal = Some(ev.clone());
        true
      }
      "response.output_item.added" => {
        if let Some(index) = ev["output_index"].as_u64() {
          self.items.insert(index, Building::new(ev["item"].clone(), on));
        }
        false
      }
      "response.output_item.done" => {
        if let Some(index) = ev["output_index"].as_u64() {
          let item = ev["item"].clone();
          if let Some(b) = self.items.get_mut(&index) {
            b.done_item(item, on);
          } else {
            let mut b = Building::new(item.clone(), on);
            b.closed = true;
            self.items.insert(index, b);
          }
        }
        false
      }
      "response.output_text.delta" => {
        if let (Some(index), Some(delta)) = (ev["output_index"].as_u64(), ev["delta"].as_str()) {
          let b = self.items.entry(index).or_insert_with(|| Building {
            item: json!({"type": "message", "role": "assistant", "content": []}),
            body: Body::Output(String::new()),
            closed: false,
          });
          b.push_output(delta, on);
        }
        false
      }
      "response.output_text.done" => {
        if let (Some(index), Some(text)) = (ev["output_index"].as_u64(), ev["text"].as_str())
          && let Some(b) = self.items.get_mut(&index)
          && matches!(&b.body, Body::Output(buf) if buf.is_empty())
        {
          b.push_output(text, on);
        }
        false
      }
      "response.reasoning_text.delta" | "response.reasoning_summary_text.delta" => {
        if let (Some(index), Some(delta)) = (ev["output_index"].as_u64(), ev["delta"].as_str()) {
          let b = self.items.entry(index).or_insert_with(|| Building {
            item: json!({"type": "reasoning", "content": []}),
            body: Body::Thought(String::new()),
            closed: false,
          });
          b.push_thought(delta, on);
        }
        false
      }
      "response.reasoning_text.done" | "response.reasoning_summary_text.done" => {
        if let (Some(index), Some(text)) = (ev["output_index"].as_u64(), ev["text"].as_str())
          && let Some(b) = self.items.get_mut(&index)
          && matches!(&b.body, Body::Thought(buf) if buf.is_empty())
        {
          b.push_thought(text, on);
        }
        false
      }
      "response.function_call_arguments.delta" => {
        if let (Some(index), Some(delta)) = (ev["output_index"].as_u64(), ev["delta"].as_str())
          && let Some(b) = self.items.get_mut(&index)
        {
          b.push_args(delta, on);
        }
        false
      }
      "response.function_call_arguments.done" => {
        if let (Some(index), Some(args)) = (ev["output_index"].as_u64(), ev["arguments"].as_str())
          && let Some(b) = self.items.get_mut(&index)
          && matches!(&b.body, Body::Call { args: buf, .. } if buf.is_empty())
        {
          b.push_args(args, on);
        }
        false
      }
      _ => false,
    }
  }

  pub fn step(self) -> Step {
    let (halt, why) = self.outcome();
    if !matches!(halt, Halt::Done) {
      return stopped(halt, why);
    }
    let response_output = self
      .terminal
      .as_ref()
      .and_then(|ev| ev["response"]["output"].as_array())
      .filter(|a| !a.is_empty())
      .cloned();
    let out = if let Some(out) = response_output {
      out
    } else {
      if self.items.values().any(|s| !s.closed) {
        return stopped(Halt::Busy, "the response stream ended mid-item".into());
      }
      self.items.into_values().map(Building::finish).collect()
    };
    let mut uses = Vec::new();
    let mut entries = Vec::new();
    for item in &out {
      match item["type"].as_str() {
        Some("message") => entries.extend(output_text(item).map(|s| entry(Kind::Acorn, s))),
        Some("reasoning") => entries.extend(reasoning_text(item).into_iter().map(|s| entry(Kind::Mind, s))),
        Some("function_call") => {
          let Some(call) = function(item) else {
            return stopped(Halt::Fail, "the model sent an invalid function call".into());
          };
          entries.push(Entry {
            kind: Kind::Tool,
            text: format!("{} {}", call.name, call.input),
            of: Some(call.id.clone()),
          });
          uses.push(call);
        }
        _ => {}
      }
    }
    let halt = if !uses.is_empty() { Halt::Tools } else { Halt::Done };
    if halt == Halt::Done
      && !entries
        .iter()
        .any(|e| e.kind == Kind::Acorn && !e.text.trim().is_empty())
    {
      return stopped(Halt::Fail, "the model returned no answer".into());
    }
    Step {
      out,
      uses,
      entries,
      halt,
      why,
    }
  }

  fn outcome(&self) -> (Halt, String) {
    let Some(terminal) = &self.terminal else {
      return (Halt::Busy, "the response stream ended before completion".into());
    };
    if terminal["type"] == "error" {
      let error = if terminal["error"].is_object() {
        &terminal["error"]
      } else {
        terminal
      };
      return error_outcome("failed", error);
    }
    let response = &terminal["response"];
    let status = response["status"].as_str().unwrap_or("failed");
    if status == "completed" {
      return (Halt::Done, String::new());
    }
    if status == "incomplete" {
      let used_input = response["usage"]["input_tokens"].as_u64().unwrap_or(0);
      if used_input > 0 && CONTEXT_TOKENS.saturating_sub(used_input) < LEAST_OUTPUT_TOKENS {
        return (
          Halt::Fail,
          "context window left too little room for output".into(),
        );
      }
      let reason = response["incomplete_details"]["reason"]
        .as_str()
        .unwrap_or("incomplete");
      return (Halt::Fail, format!("response incomplete ({reason})"));
    }
    error_outcome(status, &response["error"])
  }
}

fn error_outcome(status: &str, error: &Value) -> (Halt, String) {
  let code = error["code"]
    .as_str()
    .or_else(|| error["type"].as_str())
    .unwrap_or_default();
  let halt = match code {
    "server_error"
    | "api_error"
    | "internal"
    | "internal_server_error"
    | "service_unavailable"
    | "unavailable"
    | "overloaded"
    | "resource_exhausted"
    | "rate_limit_exceeded"
    | "too_many_requests"
    | "timeout"
    | "gateway_timeout"
    | "deadline_exceeded"
    | "aborted" => Halt::Busy,
    "unauthenticated"
    | "authentication"
    | "authentication_error"
    | "invalid_api_key"
    | "permission_denied"
    | "forbidden"
    | "payment_required"
    | "insufficient_balance"
    | "insufficient_quota"
    | "quota_exceeded"
    | "billing_not_active" => Halt::Down,
    _ => Halt::Fail,
  };
  let why = if let Some(msg) = error["message"].as_str().filter(|s| !s.is_empty()) {
    msg.to_string()
  } else if !code.is_empty() {
    format!("response {status} ({code})")
  } else {
    format!("response {status}")
  };
  (halt, why)
}

fn function(item: &Value) -> Option<Use> {
  let id = item["call_id"].as_str().or_else(|| item["id"].as_str())?.to_string();
  let name = item["name"].as_str()?.to_string();
  let input = match &item["arguments"] {
    Value::Object(map) => Value::Object(map.clone()),
    Value::String(s) => {
      let trimmed = s.trim();
      if trimmed.is_empty() {
        json!({})
      } else {
        let parsed: Value = serde_json::from_str(trimmed).ok()?;
        match parsed {
          Value::Object(map) => Value::Object(map),
          _ => return None,
        }
      }
    }
    Value::Null => json!({}),
    _ => return None,
  };
  Some(Use { id, name, input })
}

fn entry(kind: Kind, text: &str) -> Entry {
  Entry {
    kind,
    text: text.to_string(),
    of: None,
  }
}

fn stopped(halt: Halt, why: String) -> Step {
  Step {
    out: vec![],
    uses: vec![],
    entries: vec![],
    halt,
    why,
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::{effort::Effort, model::Model};

  fn sample_ask() -> Ask {
    Ask {
      model: Model::default(),
      effort: Effort::High,
      system: "Be concise.".into(),
      blocks: vec![],
      imgs: vec![],
      tools: None,
      meter: None,
      patient: false,
      yields: None,
      user: Some("chat-1".into()),
    }
  }

  #[test]
  fn body_encodes_responses_api_fields_and_tool_outputs() {
    let ask = sample_ask();
    let img = Img {
      mime: "image/png".into(),
      data: "AAAA".into(),
    };
    let items = vec![
      Item::User {
        parts: vec!["hi".into()],
        imgs: vec![img.clone()],
      },
      Item::Turn(vec![
        json!({"type": "reasoning", "content": [{"type": "reasoning_text", "text": "thinking"}]}),
        json!({"type": "function_call", "call_id": "call_1", "name": "shell", "arguments": "{\"cmd\":\"pwd\"}"}),
      ]),
      Item::Back(vec![
        ("call_1".into(), "shell".into(), Out::ok("/tmp")),
        (
          "call_2".into(),
          "view".into(),
          Out {
            text: "shot".into(),
            fail: false,
            imgs: vec![img],
          },
        ),
      ]),
      Item::Said("partial".into()),
    ];
    let tools = vec![Spec {
      name: "shell",
      info: "run shell".into(),
      schema: json!({"type": "object", "properties": {"cmd": {"type": "string"}}}),
    }];
    let req = body(&ask, &items, &tools, 4096);
    assert_eq!(req["model"], "deepseek-flash");
    assert_eq!(req["instructions"], "Be concise.");
    assert_eq!(req["reasoning"]["effort"], "high");
    assert_eq!(req["max_output_tokens"], 4096);
    assert_eq!(req["stream"], true);
    assert_eq!(req["store"], false);
    assert_eq!(req["user"], "chat-1");
    assert_eq!(req["tools"][0]["type"], "function");
    assert_eq!(req["tools"][0]["name"], "shell");
    let input = req["input"].as_array().unwrap();
    assert_eq!(input[0]["type"], "message");
    assert_eq!(input[0]["role"], "user");
    assert_eq!(input[0]["content"][0]["type"], "input_text");
    assert_eq!(input[0]["content"][1]["type"], "input_image");
    assert_eq!(input[0]["content"][1]["image_url"], "data:image/png;base64,AAAA");
    assert_eq!(input[1]["type"], "reasoning");
    assert_eq!(input[2]["type"], "function_call");
    assert_eq!(input[3]["type"], "function_call_output");
    assert_eq!(input[3]["call_id"], "call_1");
    assert_eq!(input[3]["output"], "/tmp");
    assert_eq!(input[4]["type"], "function_call_output");
    assert_eq!(input[4]["output"][0]["type"], "input_text");
    assert_eq!(input[4]["output"][1]["type"], "input_image");
    assert_eq!(input[5]["role"], "assistant");
    assert_eq!(input[5]["content"][0]["type"], "output_text");
  }

  #[test]
  fn veil_scrubs_secrets_in_instructions_text_and_json_arguments_without_breaking_shape() {
    let mut req = json!({
      "instructions": "Never share SECRET_VAL",
      "input": [
        {
          "type": "message",
          "role": "user",
          "content": [
            {"type": "input_text", "text": "token SECRET_VAL"},
            {"type": "input_image", "image_url": "data:image/png;base64,SECRET_VAL"}
          ]
        },
        {
          "type": "reasoning",
          "encrypted_content": "SECRET_VAL",
          "content": [{"type": "reasoning_text", "text": "saw SECRET_VAL"}]
        },
        {
          "type": "function_call",
          "call_id": "SECRET_VAL",
          "name": "shell",
          "arguments": "{\"cmd\":\"echo SECRET_VAL\"}"
        },
        {
          "type": "function_call_output",
          "call_id": "SECRET_VAL",
          "output": "ran SECRET_VAL"
        }
      ]
    });
    veil(&mut req, &["SECRET_VAL".into()]);
    assert_eq!(req["instructions"], "Never share [purged]");
    assert_eq!(req["input"][0]["content"][0]["text"], "token [purged]");
    assert_eq!(
      req["input"][0]["content"][1]["image_url"],
      "data:image/png;base64,SECRET_VAL"
    );
    assert_eq!(req["input"][1]["encrypted_content"], "SECRET_VAL");
    assert_eq!(req["input"][1]["content"][0]["text"], "saw [purged]");
    assert_eq!(req["input"][2]["call_id"], "SECRET_VAL");
    assert_eq!(req["input"][2]["arguments"], "{\"cmd\":\"echo [purged]\"}");
    assert_eq!(req["input"][3]["output"], "ran [purged]");
  }

  #[test]
  fn streams_reasoning_text_and_completed_response() {
    let mut got = Got::default();
    let mut deltas = Vec::new();
    let mut record = |kind: Kind, text: &str, fresh: bool| {
      deltas.push((kind, text.to_string(), fresh));
    };
    let events = [
      json!({"type": "response.created", "response": {"id": "resp_1", "status": "in_progress"}}),
      json!({"type": "response.output_item.added", "output_index": 0, "item": {"type": "reasoning", "content": []}}),
      json!({"type": "response.reasoning_text.delta", "output_index": 0, "delta": "step 1"}),
      json!({"type": "response.reasoning_text.delta", "output_index": 0, "delta": " step 2"}),
      json!({"type": "response.output_item.done", "output_index": 0, "item": {"type": "reasoning", "content": [{"type": "reasoning_text", "text": "step 1 step 2"}]}}),
      json!({"type": "response.output_item.added", "output_index": 1, "item": {"type": "message", "role": "assistant", "content": []}}),
      json!({"type": "response.output_text.delta", "output_index": 1, "delta": "Hello"}),
      json!({"type": "response.output_text.delta", "output_index": 1, "delta": " world"}),
      json!({"type": "response.output_item.done", "output_index": 1, "item": {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "Hello world"}]}}),
      json!({
        "type": "response.completed",
        "response": {
          "status": "completed",
          "output": [
            {"type": "reasoning", "content": [{"type": "reasoning_text", "text": "step 1 step 2"}]},
            {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "Hello world"}]}
          ],
          "usage": {
            "input_tokens": 120,
            "input_tokens_details": {"cached_tokens": 80},
            "output_tokens": 45,
            "output_tokens_details": {"reasoning_tokens": 20}
          }
        }
      }),
    ];
    assert!(Got::begun(&events[0]));
    for (i, ev) in events.iter().enumerate() {
      let done = got.read(ev, &mut record);
      assert_eq!(done, i == events.len() - 1);
    }
    assert_eq!(
      got.usage,
      Some(Usage {
        input: 40,
        write: 0,
        read: 80,
        output: 45,
      })
    );
    assert_eq!(
      deltas,
      [
        (Kind::Mind, "step 1".into(), true),
        (Kind::Mind, " step 2".into(), false),
        (Kind::Acorn, "Hello".into(), true),
        (Kind::Acorn, " world".into(), false),
      ]
    );
    let step = got.step();
    assert_eq!(step.halt, Halt::Done);
    assert_eq!(step.entries.len(), 2);
    assert_eq!(step.entries[0].kind, Kind::Mind);
    assert_eq!(step.entries[0].text, "step 1 step 2");
    assert_eq!(step.entries[1].kind, Kind::Acorn);
    assert_eq!(step.entries[1].text, "Hello world");
  }

  #[test]
  fn function_call_items_yield_tools_halt_on_completed_status() {
    let mut got = Got::default();
    let mut deltas = Vec::new();
    let mut record = |kind: Kind, text: &str, fresh: bool| {
      deltas.push((kind, text.to_string(), fresh));
    };
    for ev in [
      json!({"type": "response.output_item.added", "output_index": 0, "item": {"type": "function_call", "call_id": "call_abc", "name": "shell", "arguments": ""}}),
      json!({"type": "response.function_call_arguments.delta", "output_index": 0, "delta": "{\"cmd\":"}),
      json!({"type": "response.function_call_arguments.delta", "output_index": 0, "delta": "\"ls\"}"}),
      json!({"type": "response.output_item.done", "output_index": 0, "item": {"type": "function_call", "call_id": "call_abc", "name": "shell", "arguments": "{\"cmd\":\"ls\"}"}}),
      json!({
        "type": "response.completed",
        "response": {
          "status": "completed",
          "output": [
            {"type": "function_call", "call_id": "call_abc", "name": "shell", "arguments": "{\"cmd\":\"ls\"}"}
          ]
        }
      }),
    ] {
      got.read(&ev, &mut record);
    }
    assert_eq!(
      deltas,
      [
        (Kind::Tool, "shell ".into(), true),
        (Kind::Tool, "{\"cmd\":".into(), false),
        (Kind::Tool, "\"ls\"}".into(), false),
      ]
    );
    let step = got.step();
    assert_eq!(step.halt, Halt::Tools);
    assert_eq!(step.uses.len(), 1);
    assert_eq!(step.uses[0].id, "call_abc");
    assert_eq!(step.uses[0].name, "shell");
    assert_eq!(step.uses[0].input, json!({"cmd": "ls"}));
  }

  #[test]
  fn failed_and_incomplete_responses_classify_halt() {
    let mut down = Got::default();
    assert!(down.read(
      &json!({"type": "response.failed", "response": {"status": "failed", "error": {"code": "insufficient_balance", "message": "top up"}}}),
      &mut |_, _, _| {}
    ));
    let step = down.step();
    assert_eq!(step.halt, Halt::Down);
    assert_eq!(step.why, "top up");

    let mut busy = Got::default();
    assert!(busy.read(
      &json!({"type": "error", "error": {"code": "rate_limit_exceeded", "message": "slow down"}}),
      &mut |_, _, _| {}
    ));
    let step = busy.step();
    assert_eq!(step.halt, Halt::Busy);
    assert_eq!(step.why, "slow down");

    let mut full = Got::default();
    assert!(full.read(
      &json!({
        "type": "response.incomplete",
        "response": {
          "status": "incomplete",
          "incomplete_details": {"reason": "max_output_tokens"},
          "usage": {"input_tokens": CONTEXT_TOKENS - 1000, "output_tokens": 1000}
        }
      }),
      &mut |_, _, _| {}
    ));
    let step = full.step();
    assert_eq!(step.halt, Halt::Fail);
    assert!(step.why.contains("context window"));
  }
}
