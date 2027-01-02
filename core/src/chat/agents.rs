//! Agents
//! ======
//! An agent (given one task by `delegate`) has a name and a log; each
//! call gets its context and its whole log, so a told agent goes on even
//! after a quit; its replies reach the chat as one "[Name]" message.
//! Every caller's tools (`Kit`) run here, the assistant's and the agents'.

use super::{Chat, Engine};
use crate::ai::{self, Handle, Out, Spec, Toolbox};
use crate::effort::Effort;
use crate::model::Model;
use crate::tools::{self, MAIN, SUB_NOTE};
use crate::wire::{Event, Live};
use crate::{Block, Kind, Served, clip, config, memory};
use futures_util::FutureExt as _;
use futures_util::future::BoxFuture;
use serde_json::Value;
use std::path::PathBuf;
use std::sync::{Arc, Weak};
use tokio_util::sync::CancellationToken;

use crate::memory::AgentMeta;
use crate::roles::{self, ContextMode};

struct Task {
  text: String,
  name: Option<String>,
  meta: AgentMeta,
}

impl Task {
  fn parse(item: &Value, defaults: &Value) -> Result<Self, Out> {
    let task = item
      .as_str()
      .or_else(|| item["task"].as_str())
      .unwrap_or_default()
      .trim();
    if task.is_empty() {
      return Err(Out::fail("Give a nonempty task."));
    }
    let field = |key: &str| item.get(key).unwrap_or(&defaults[key]);
    let role = match field("role") {
      Value::Null => None,
      Value::String(name) => Some(roles::find(name).map_err(|e| Out::fail(e.to_string()))?),
      _ => return Err(Out::fail("Give a role name.")),
    };
    let name = match &item["name"] {
      Value::Null => None,
      Value::String(name) if roles::valid_name(name.trim()) => Some(name.trim().to_owned()),
      _ => return Err(Out::fail("Invalid freelancer name.")),
    };
    let model = match field("model") {
      Value::Null => role
        .as_ref()
        .and_then(|r| r.model.clone())
        .unwrap_or_else(|| config::get().llm_model.clone()),
      m => requested_model(m)?,
    };
    let effort = match field("effort") {
      Value::Null => role.as_ref().and_then(|r| r.effort),
      v => Some(v.as_str().and_then(Effort::parse).ok_or_else(|| no_effort(v))?),
    };
    let context = match field("context") {
      Value::Null => role.as_ref().map_or_default(|r| r.context),
      v => serde_json::from_value(v.clone()).map_err(|_| Out::fail("Context must be brief or chat."))?,
    };
    let meta = AgentMeta {
      model,
      effort,
      context,
      role: role.as_ref().map(|r| r.name.clone()),
      instructions: role.map_or_default(|r| r.instructions),
    };
    Ok(Self {
      text: task.into(),
      name,
      meta,
    })
  }
}
/// An agent: its model and effort, what it does, what streams
/// (and its end kept back, `Chat::tail`), its tool calls awaiting their
/// results, the view its calls get, its replies so far.
pub struct Agent {
  pub name: String,
  meta: AgentMeta,
  doing: Doing,
  pub(super) live: Vec<Live>,
  pub(super) tail: String,
  pub(super) calls: Vec<(String, String)>,
  view: View,
  replies: Vec<String>,
}

/// The chat's view as an agent's calls get it, and how many secrets were
/// purged as it was read: a call veils those purged since (`Kit::purged`).
#[derive(Clone, Default)]
struct View {
  blocks: Vec<Block>,
  since: usize,
}

/// What an agent does. Told while idle, it starts (its message in its
/// log, its call waiting for the chat's view), then calls, each call
/// after the one before under one lock, till it reports and is idle
/// again. Starting and calling, it is at work: listed, kept for a
/// restart, and fired by `fire` or a quit.
enum Doing {
  Idle,
  Starting,
  /// `again`: a tell reached the log after this call closed its inbox.
  Calling {
    call: Handle,
    again: bool,
  },
}

impl Agent {
  fn new(name: &str, meta: AgentMeta, view: View) -> Agent {
    Agent {
      name: name.into(),
      meta,
      doing: Doing::Idle,
      live: vec![],
      tail: String::new(),
      calls: vec![],
      view,
      replies: vec![],
    }
  }
}

/// A number, or one said as a string ("8"), as models sometimes give it.
fn number(v: &Value) -> Option<u64> {
  v.as_u64().or_else(|| v.as_str()?.trim().parse().ok())
}

/// An effort asked for that there is none of.
fn no_effort(given: &Value) -> Out {
  let given = given.as_str().map_or_else(|| given.to_string(), str::to_string);
  Out::fail(format!(
    "No effort {given}; one of {}.",
    crate::effort::names().join(", ")
  ))
}

fn requested_model(given: &Value) -> Result<Model, Out> {
  if given.is_null() {
    return Ok(config::get().llm_model.clone());
  }
  given
    .as_str()
    .and_then(Model::parse)
    .ok_or_else(|| Out::fail("Model must be a non-empty model id."))
}

/// An agent's report as logged: `[Name]` on its own line, its replies,
/// and a line naming its whole chat (the model reads who sent it).
pub fn report_text(name: &str, text: &str) -> String {
  format!("[{name}]\n{text}\n\nFull chat: unfold(\"{name}\")")
}

/// A caller's tools: Acorn's (`who` MAIN) or an agent's.
pub struct Kit {
  engine: Weak<Engine>,
  /// Its assistant's work dir.
  work: PathBuf,
  who: String,

  /// What stops the turn the call serves (an agent's view waits on it).
  halt: CancellationToken,
  bridges: Vec<Arc<dyn crate::bridge::Bridge>>,
  /// How many secrets were purged as its call's prompt was read.
  since: usize,
}

impl Toolbox for Kit {
  fn specs(&self) -> Vec<Spec> {
    let mut specs = tools::list(&self.who);
    specs.extend(self.bridges.iter().flat_map(|b| b.specs()));
    specs
  }

  /// Each as given, and as a fact's subject or predicate would hold it.
  fn purged(&self) -> Vec<String> {
    let Some(engine) = self.engine.upgrade() else {
      return Vec::new();
    };
    let chat = engine.lock();
    let since = chat.secrets.iter().skip(self.since);
    since.flat_map(|s| [s.clone(), crate::facts::key(s)]).collect()
  }

  fn call(&self, name: String, input: Value, cancel: CancellationToken) -> BoxFuture<'static, Out> {
    let (engine, cwd, halt) = (self.engine.clone(), self.work.join(&self.who), self.halt.clone());
    if let Some(bridge) = self.bridges.iter().find(|b| b.specs().iter().any(|s| s.name == name)) {
      return bridge.call(name, input, cancel);
    }
    let specs = (name == "abilities").then(|| self.specs());
    let who = self.who.clone();
    async move {
      let Some(engine) = engine.upgrade() else {
        return Out::fail("Acorn quit.");
      };
      if let Some(specs) = specs {
        let part = if who == MAIN {
          "Acorn, the user's assistant".into()
        } else {
          format!("{who}, a freelancer working for Acorn")
        };
        let project = input["dir"].as_str().unwrap_or_default().to_string();
        return Out::ok(crate::extend::abilities(
          &config::get().dir,
          &part,
          &specs,
          &cwd,
          &project,
        ));
      }
      if name == "luau" {
        let kind = if who == MAIN { Served::Chat } else { Served::Agent };
        let meter = engine.lock().meter(kind);
        return crate::luau::run(&input, cwd, cancel, meter).await;
      }
      engine.tool(&who, cwd, &name, input, cancel, halt).await
    }
    .boxed()
  }
}

/// The biggest file `send_file` sends (Telegram's most for a bot).
const SEND_BYTES: u64 = 50 << 20;

/// A field of a tool's input as a number, else `def`.
fn num(input: &Value, k: &str, def: u64) -> u64 {
  number(&input[k]).unwrap_or(def)
}

/// A field of a tool's input as text, trimmed; none: empty.
fn text(input: &Value, k: &str) -> String {
  input[k].as_str().unwrap_or_default().trim().to_string()
}

/// Whether a tool's id names an agent (a name), not a message (a number).
fn names_agent(id: &str) -> bool {
  id.starts_with(|c: char| c.is_ascii_alphabetic())
}

/// Work on the disk (SQLite, a file), off the async workers: what it
/// gave, else why not (its own failure, or its task's).
async fn off<T, E>(work: impl FnOnce() -> Result<T, E> + Send + 'static) -> Result<T, String>
where
  T: Send + 'static,
  E: std::fmt::Display + Send + 'static,
{
  match tokio::task::spawn_blocking(work).await {
    Ok(got) => got.map_err(|err| err.to_string()),
    Err(err) => Err(err.to_string()),
  }
}

impl Engine {
  async fn tool(
    self: Arc<Self>,
    who: &str,
    cwd: PathBuf,
    name: &str,
    input: Value,
    cancel: CancellationToken,
    halt: CancellationToken,
  ) -> Out {
    let str = |k: &str| text(&input, k);
    // Enforce the boundary even for calls not advertised in the tool schema.
    if who != MAIN && !matches!(name, "unfold" | "date" | "search" | "list_skills" | "load_skill") {
      return Out::fail("Unavailable to freelancers.");
    }
    match name {
      "unfold" if who != MAIN => match number(&input["id"]) {
        Some(id) => Out::ok(self.lock().mem.agent_unfold(
          who,
          id,
          num(&input, "around", 0),
          num(&input, "at", 0) as usize,
        )),
        None => Out::fail("Give a numeric id in your own chat."),
      },
      "unfold" => self.unfold(&input),
      "date" => {
        let Some(id) = number(&input["id"]) else {
          return Out::fail("Give a numeric message id.");
        };
        let chat = self.lock();
        Out::ok(if who == MAIN {
          chat.mem.date(id)
        } else {
          chat.mem.agent_date(who, id)
        })
      }
      "search" => Out::ok(self.search_tool(who, &input)),
      "list_skills" => {
        Out::ok(crate::skills::list_for(&crate::skills::roots(&cwd, &str("dir")), &str("task"), &cancel).await)
      }
      "load_skill" => {
        crate::skills::load(&crate::skills::roots(&cwd, &str("dir")), &str("name")).map_or_else(Out::fail, Out::ok)
      }
      "delegate" => self.delegate_tool(&input, &halt).await,
      "tell" => Out::ok(self.tell_agent(&str("name"), &str("message")).await),
      "fire" => self.fire(Some(str("name")).filter(|n| !n.is_empty())),
      "send_file" => self.send_file(cwd.join(str("path")), str("caption")).await,
      "usage" => {
        let days = num(&input, "days", 7).clamp(1, 366) as i64;
        match tokio::task::spawn_blocking(move || super::usage::told(days)).await {
          Ok(Ok(report)) => Out::ok(report),
          Ok(Err(err)) => Out::fail(format!("Cannot read usage: {err:#}")),
          Err(err) => Out::fail(err.to_string()),
        }
      }
      "set_timer" | "list_timers" | "cancel_timer" => {
        let chat = self.lock().id.clone();
        crate::timers::tool(&chat, name, &input).map_or_else(Out::fail, Out::ok)
      }
      "import" => self.import_tool(&input).await,
      "export" => self
        .export()
        .await
        .map_or_else(Out::fail, |file| Out::ok(format!("Saved as {}.", file.display()))),
      "tree" => self.tree().await.map_or_else(Out::fail, |file| {
        Out::ok(format!("Opened in the browser: {}.", file.display()))
      }),
      "list_roles" => roles::list(&str("query")).map_or_else(|e| Out::fail(e.to_string()), Out::ok),
      "save_role" => serde_json::from_value(input)
        .map_err(anyhow::Error::from)
        .and_then(roles::save)
        .map_or_else(|e| Out::fail(e.to_string()), Out::ok),
      "remove_role" => roles::remove(&str("name")).map_or_else(|e| Out::fail(e.to_string()), Out::ok),
      "remember" => self.remember(&input).await,
      "forget" => self.forget(&input).await,
      "purge" | "unpurge" => self.purge_tool(&input, name == "unpurge"),
      "pin" | "unpin" => self
        .lock()
        .pin(number(&input["id"]), name == "unpin")
        .map_or_else(Out::fail, Out::ok),
      "extend" => crate::extend::extend(
        &config::get().dir,
        &str("kind"),
        &str("name"),
        input["text"].as_str().unwrap_or_default(),
      )
      .map_or_else(Out::fail, Out::ok),

      _ => Out::fail(format!("No tool {name}.")),
    }
  }

  /// A line of the chat opened (a message whole with optional surrounding
  /// context `around`, or multi-level summary expansion `depth`), an agent's
  /// log when explicitly requested.
  fn unfold(&self, input: &Value) -> Out {
    let at = num(input, "at", 0) as usize;

    let mut chat = self.lock();
    let n = num(input, "n", 1);
    let depth = num(input, "depth", 1) as u32;
    let around = num(input, "around", 0);
    match &input["id"] {
      Value::String(id) if names_agent(id) => {
        let log = chat.mem.agent_show(id);
        chat.mem.look("unfold", usize::from(!log.starts_with("No agent ")));
        Out::ok(clip::page(&log, at))
      }
      id => {
        let id = number(id).unwrap_or(u64::MAX);
        let imgs = if n == 1 && at == 0 { chat.mem.images(id) } else { vec![] };
        Out {
          imgs,
          ..Out::ok(chat.mem.unfold_with(id, n, at, depth, around))
        }
      }
    }
  }

  /// Unified hybrid search across facts, memory notebook, verbatim chat
  /// messages, tree summaries, and agent logs.
  fn search_tool(&self, who: &str, input: &Value) -> String {
    let query = text(input, "query");
    if query.is_empty() {
      return "Give query: words, names, or IDs to search for.".into();
    }
    let scope = match text(input, "scope").to_lowercase().as_str() {
      "facts" => "facts",
      "notes" => "notes",
      "chat" | "messages" => "chat",
      "summaries" | "tree" => "summaries",
      "agents" => "agents",
      _ => "all",
    };
    let n = (num(input, "n", 10) as usize).clamp(1, memory::HITS);
    let kind_filter = memory::KindFilter::parse(&text(input, "kind"));
    let since_str = text(input, "since");
    let until_str = text(input, "until");
    let sort = memory::Sort::parse(&text(input, "sort"));

    let chat = self.lock();
    let me_id = chat.id.clone();
    let opts = memory::SearchOpts {
      kind: kind_filter,
      since: (!since_str.is_empty()).then_some(since_str.as_str()),
      until: (!until_str.is_empty()).then_some(until_str.as_str()),
      sort,
      limit: n,
    };

    let want = |s: &str| scope == "all" || scope == s;
    let mut sections: Vec<String> = Vec::new();
    let mut total_hits = 0usize;

    let format_hits = |hits: &[memory::Hit]| -> String {
      hits
        .iter()
        .map(|h| format!("{}|{}", h.label, h.snippet))
        .collect::<Vec<_>>()
        .join("\n")
    };
    if who != MAIN {
      let (hits, _) = chat.mem.search_log(who, &query, &opts);
      chat.mem.look("search", hits.len());
      return if hits.is_empty() {
        "No matches.".into()
      } else {
        format_hits(&hits)
      };
    }
    if want("facts") {
      let hits = crate::facts::search(&me_id, &query, n);
      total_hits += hits.len();
      if !hits.is_empty() {
        sections.push(if scope == "facts" {
          format_hits(&hits)
        } else {
          format!("## Facts\n{}", format_hits(&hits))
        });
      }
    }
    if want("notes") {
      let hits = chat.mem.search_notes(&query, n);
      total_hits += hits.len();
      if !hits.is_empty() {
        sections.push(if scope == "notes" {
          format_hits(&hits)
        } else {
          format!("## Memory Notebook\n{}", format_hits(&hits))
        });
      }
    }
    if want("chat") {
      let (hits, relaxed) = chat.mem.search_log(memory::CHAT, &query, &opts);
      total_hits += hits.len();
      if !hits.is_empty() {
        let head = if relaxed {
          "## Chat messages (relaxed match)"
        } else {
          "## Chat messages"
        };
        sections.push(if scope == "chat" {
          format_hits(&hits)
        } else {
          format!("{head}\n{}", format_hits(&hits))
        });
      }
    }
    if want("summaries") {
      let hits = chat.mem.search_summaries(&query, n);
      total_hits += hits.len();
      if !hits.is_empty() {
        sections.push(if scope == "summaries" {
          format_hits(&hits)
        } else {
          format!("## Summaries\n{}", format_hits(&hits))
        });
      }
    }
    if scope == "agents" {
      let agent = text(input, "agent");
      let hits = chat
        .mem
        .search_agents(&query, n, (!agent.is_empty()).then_some(agent.as_str()));
      total_hits += hits.len();
      if !hits.is_empty() {
        sections.push(format_hits(&hits));
      }
    }

    chat.mem.look("search", total_hits);
    if sections.is_empty() {
      "No matches.".into()
    } else {
      sections.join("\n\n")
    }
  }

  async fn delegate_tool(self: &Arc<Self>, input: &Value, halt: &CancellationToken) -> Out {
    let Some(items) = input["tasks"].as_array() else {
      return Out::fail("Give tasks as an array.");
    };
    let tasks = items
      .iter()
      .map(|item| Task::parse(item, input))
      .collect::<Result<Vec<_>, _>>();
    match tasks {
      Ok(tasks) => Out::ok(self.delegate(tasks, halt).await),
      Err(why) => why,
    }
  }

  /// The agent named, or every one at work (None), fired.
  fn fire(&self, name: Option<String>) -> Out {
    let mut chat = self.lock();
    let at = chat
      .working()
      .into_iter()
      .filter(|w| name.as_ref().is_none_or(|n| n == w))
      .collect::<Vec<_>>();
    chat.stop_agents(name.as_deref());
    chat.change();
    match (at.is_empty(), name) {
      (true, Some(name)) => Out::fail(format!("No agent {name} at work.")),
      (true, None) => Out::ok("No agent was at work."),
      _ => Out::ok(format!("Fired {}.", at.join(", "))),
    }
  }

  /// A file shown to the user: kept with the chat's media, in a message
  /// of the assistant's.
  async fn send_file(&self, path: PathBuf, caption: String) -> Out {
    match tokio::fs::metadata(&path).await {
      Ok(m) if !m.is_file() => return Out::fail(format!("{} is not a file.", path.display())),
      Ok(m) if m.len() > SEND_BYTES => {
        return Out::fail(format!("{} is over 50 MB, the most sent.", path.display()));
      }
      Ok(_) => {}
      Err(err) => return Out::fail(format!("{}: {err}", path.display())),
    }
    let bytes = match tokio::fs::read(&path).await {
      Ok(bytes) => bytes,
      Err(err) => return Out::fail(format!("{}: {err}", path.display())),
    };
    let dir = self.lock().mem.dir.clone();
    let name = match off(move || memory::media_add(&dir, &bytes)).await {
      Ok(name) => name,
      Err(why) => return Out::fail(format!("Not sent: {why}")),
    };
    let msg = memory::Msg {
      images: vec![name],
      ..memory::Msg::new(Kind::Acorn, caption)
    };
    self.lock().hold(move |chat| {
      chat.push_msg(msg);
    });
    Out::ok(format!("Sent {}: the user sees it in the chat.", path.display()))
  }

  async fn remember(&self, input: &Value) -> Out {
    let (me, chat, msg) = {
      let chat = self.lock();
      (chat.id.clone(), chat.id.clone(), chat.mem.count.saturating_sub(1))
    };
    let fact = crate::facts::Fact {
      subject: text(input, "subject"),
      predicate: text(input, "predicate"),
      value: text(input, "value"),
      many: input["many"].as_bool().unwrap_or(false),
      chat,
      msg,
    };
    off(move || crate::facts::remember(&me, fact))
      .await
      .map_or_else(|why| Out::fail(format!("Not kept: {why}")), Out::ok)
  }

  async fn forget(&self, input: &Value) -> Out {
    let me = self.lock().id.clone();
    let Some(id) = number(&input["id"]) else {
      return Out::fail("Give id: the fact's number.");
    };
    off(move || crate::facts::forget(&me, id))
      .await
      .map_or_else(|why| Out::fail(format!("Not forgotten: {why}")), Out::ok)
  }

  /// A text, a message of the chat or one of an agent's purged, or
  /// (`back`) a message taken back.
  fn purge_tool(&self, input: &Value, back: bool) -> Out {
    let mut chat = self.lock();
    if let (false, Some(text)) = (back, input["text"].as_str()) {
      return Out::ok(chat.purge_text(text));
    }
    match &input["id"] {
      Value::String(name) if names_agent(name) => match input["n"].as_u64() {
        Some(n) => Out::ok(chat.purge(Some(name), n, back)),
        None => Out::fail("Give n: the index of the message in the agent's chat."),
      },
      id => Out::ok(chat.purge(None, number(id).unwrap_or(u64::MAX), back)),
    }
  }

  async fn delegate(self: &Arc<Self>, tasks: Vec<Task>, halt: &CancellationToken) -> String {
    if tasks.is_empty() {
      return "No tasks.".into();
    }
    let view = if tasks.iter().any(|t| t.meta.context == ContextMode::Chat) {
      match self.view(halt).await {
        Ok(v) => v,
        Err(why) => return why,
      }
    } else {
      View::default()
    };
    let names: Vec<_> = tasks
      .into_iter()
      .map(|task| {
        let mut chat = self.lock();
        let view = if task.meta.context == ContextMode::Chat {
          view.clone()
        } else {
          View {
            blocks: vec![],
            since: chat.secrets.len(),
          }
        };
        chat.start(task, view)
      })
      .collect();
    format!(
      "Delegated to {}. Each one's report will reach you as a message when it finishes.",
      names.join(", ")
    )
  }

  /// A message to an agent, logged: one calling stops what it does and
  /// reads it; one starting reads it as it starts; an idle one starts,
  /// going on from its chat.
  pub(super) async fn tell_agent(self: &Arc<Self>, name: &str, message: &str) -> String {
    let (halt, context) = {
      let mut chat = self.lock();
      let Some(agent) = chat.agent(name) else {
        return format!("No agent {name} to tell.");
      };
      let reply = match &mut agent.doing {
        Doing::Calling { call, .. } if call.stopped() => {
          Some(format!("{name} is stopping; your message stays in its log."))
        }
        Doing::Calling { call, again } => {
          *again = !call.send(crate::Say {
            text: message.into(),
            cut: true,
            ..Default::default()
          });
          Some(format!("Sent. {name}'s report will answer your message."))
        }
        Doing::Starting => Some(format!(
          "Sent. {name} reads it as it starts; its reply will reach you as a message."
        )),
        Doing::Idle => {
          agent.doing = Doing::Starting;
          agent.replies.clear();
          None
        }
      };
      let context = agent.meta.context;
      chat.push(Some(name), Kind::User, message);
      if let Some(reply) = reply {
        return reply;
      }
      chat.change();
      (chat.halt.clone(), context)
    };
    let view = if context == ContextMode::Brief {
      View {
        blocks: vec![],
        since: self.lock().secrets.len(),
      }
    } else {
      match self.view(&halt).await {
        Ok(view) => view,
        Err(why) => return why,
      }
    };
    let mut chat = self.lock();
    let Some(agent) = chat.agents.get_mut(name) else {
      return format!("No agent {name} to tell.");
    };
    match agent.doing {
      Doing::Idle => return format!("{name} was fired before it began; your message stays in its log."),
      // another tell started it meanwhile, its call reading this message
      Doing::Calling { .. } => {}
      Doing::Starting => {
        agent.view = view;
        if let Some(call) = chat.call_agent(name) {
          tokio::spawn(self.clone().run(name.to_string(), call));
        }
      }
    }
    format!("Sent. {name}'s reply will reach you as a message.")
  }

  /// The chat's view, durable memory (facts, memory notebook, pins) and whole
  /// tail; else why there is none (work stopped).
  async fn view(&self, halt: &CancellationToken) -> Result<View, String> {
    let from = {
      let mut chat = self.lock();
      let count = chat.mem.count;
      chat.mem.advance_hot(count)
    };
    if !self.settle(from, halt).await {
      return Err("Stopped.".into());
    }
    let chat = self.lock();
    let facts = crate::facts::prompt(&chat.id);
    let plan = chat.mem.plan(&memory::PlanInput {
      from,
      exclude: &[],
      mandatory_bytes: chat.share().system.len() + 8_192,
      facts: &facts,
      budget: memory::Budget::for_view(chat.mem.view.high),
    });
    let (blocks, _) = plan.render_blocks(&chat.mem);
    Ok(View {
      blocks,
      since: chat.secrets.len(),
    })
  }

  /// An agent's calls, `call` first, while a message waits in its log
  /// (told too late for the call before); then its report.
  async fn run(self: Arc<Self>, name: String, mut call: ai::Call) {
    loop {
      let end = call.end().await;
      let mut chat = self.lock();
      let Some(agent) = chat.agents.get_mut(&name) else {
        return;
      };
      let Doing::Calling { call: handle, again } = &agent.doing else {
        return;
      };
      let fired = handle.stopped();
      agent.replies.push(if end.ok {
        end.text
      } else {
        format!("failed: {}", end.text)
      });
      if fired || (!again && end.left.is_empty()) {
        agent.doing = Doing::Idle;
        let text = report_text(&name, &agent.replies.join("\n\n"));
        chat.report(&name, text, fired);
        chat.change();
        return;
      }
      // the next call starts under the lock this one ended in, so the
      // agent is never seen idle between them
      match chat.call_agent(&name) {
        Some(next) => call = next,
        None => return,
      }
    }
  }
}

impl Chat {
  /// A caller's tools: Acorn's (None), or an agent's.
  pub(super) fn kit(&self, agent: Option<&Agent>) -> Arc<dyn Toolbox> {
    Arc::new(Kit {
      engine: self.this.clone(),
      work: config::get().work.clone(),
      who: agent.map_or(MAIN, |a| a.name.as_str()).to_string(),

      halt: self.halt.clone(),
      bridges: if agent.is_none() { crate::bridge::all() } else { vec![] },
      since: agent.map_or(self.secrets.len(), |a| a.view.since),
    })
  }

  /// An agent started on its task, its log opened with what it is.
  fn start(&mut self, task: Task, view: View) -> String {
    let name = match self.mem.agent_new(task.name.as_deref(), &task.meta) {
      Ok(name) => name,
      Err(err) => return format!("(no agent: {err})"),
    };
    let _ = std::fs::create_dir_all(config::get().work.clone().join(&name));
    self.agents.insert(name.clone(), Agent::new(&name, task.meta, view));
    self.push(Some(&name), Kind::Note, SUB_NOTE);
    self.push(Some(&name), Kind::User, &task.text);
    if let Some(call) = self.call_agent(&name) {
      tokio::spawn(self.engine().run(name.clone(), call));
    }
    name
  }

  /// An agent's next call, started: it is at work, calling.
  fn call_agent(&mut self, name: &str) -> Option<ai::Call> {
    let ask = self.agent_ask(name)?;
    let call = ai::ask(ask, self.on_events(Some(name.to_string())));
    self.agents.get_mut(name)?.doing = Doing::Calling {
      call: call.handle.clone(),
      again: false,
    };
    self.change();
    Some(call)
  }

  /// An agent; one not met since Acorn started is taken back from its row, idle.
  fn agent(&mut self, name: &str) -> Option<&mut Agent> {
    if !self.agents.contains_key(name) {
      self.mem.agent(name)?;
      let meta = self.mem.agent_settings(name);
      self.agents.insert(name.into(), Agent::new(name, meta, View::default()));
    }
    self.agents.get_mut(name)
  }

  /// An agent call uses its own effort, then the configured default, then
  /// its model's recommended default.
  fn agent_ask(&self, name: &str) -> Option<ai::Ask> {
    let agent = self.agents.get(name)?;
    let log = Block::new(self.mem.agent_reads(name), true);
    let system = tools::system(&tools::sub(&config::get().work, &agent.meta));
    let effort = agent
      .meta
      .effort
      .or(config::get().agents)
      .unwrap_or(config::get().llm_reasoning_effort);
    let mut blocks = if agent.meta.context == ContextMode::Chat {
      agent.view.blocks.clone()
    } else {
      vec![]
    };
    blocks.push(log);
    Some(ai::Ask {
      model: agent.meta.model.clone(),
      effort,
      system,
      blocks,
      tools: Some(self.kit(Some(agent))),
      meter: Some(self.meter(Served::Agent)),
      ..self.share()
    })
  }

  /// The agents at work.
  pub(super) fn working(&self) -> Vec<String> {
    self
      .agents
      .values()
      .filter(|a| !matches!(a.doing, Doing::Idle))
      .map(|a| a.name.clone())
      .collect()
  }

  /// The agents at work now, at the start of each of Acorn's calls'
  /// messages: read from their calls, so the list can't drift from the
  /// truth.
  pub(super) fn at_work(&self) -> Block {
    let names = self.working();
    let list = if names.is_empty() {
      "none.".into()
    } else {
      format!("{}.", names.join(", "))
    };
    Block::new(format!("Agents at work now: {list}\n\n"), false)
  }

  /// Every agent at work (None), or the one named: one starting goes
  /// back to idle, one calling is stopped (its report, as it ends, left
  /// unanswered).
  pub(super) fn stop_agents(&mut self, name: Option<&str>) {
    for agent in self.agents.values_mut().filter(|a| name.is_none_or(|n| n == a.name)) {
      match &mut agent.doing {
        Doing::Idle => {}
        Doing::Starting => agent.doing = Doing::Idle,
        Doing::Calling { call, .. } => call.stop(),
      }
    }
  }

  /// An agent's page: its log, and what streams.
  pub(super) fn agent_page(&self, name: &str) {
    let log = self.mem.agent(name).map(|log| {
      log
        .into_iter()
        .map(|r| crate::wire::Entry {
          kind: r.kind,
          text: r.text,
          date: r.date,
          images: r.images,
          spend: None,
          via: None,
        })
        .collect()
    });
    self.all(Event::Agent { name: name.into(), log });
    let live = self.agents.get(name).map_or_default(|a| a.live.clone());
    self.all(Event::Live {
      agent: Some(name.into()),
      live,
    });
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[tokio::test]
  async fn memory_tools_cannot_cross_logs_even_with_explicit_scope() {
    use serde_json::json;
    let dir = tempfile::tempdir().unwrap();
    let engine = crate::chat::tests::open(dir.path());
    let kit = {
      let mut chat = engine.lock();
      chat.push(None, Kind::User, "quartz mainonly");
      for (name, text) in [("Vera", "quartz ownonly"), ("Warren", "quartz peeronly")] {
        chat.mem.agent_new(Some(name), &AgentMeta::default()).unwrap();
        chat.mem.agent_push(name, Kind::User, text).unwrap();
      }
      let agent = chat.agent("Vera").unwrap();
      agent.view.blocks.push(Block::new("hidden snapshot", false));
      let ask = chat.agent_ask("Vera").unwrap();
      assert_eq!(ask.blocks.len(), 1);
      assert!(ask.blocks[0].text.contains("ownonly"));
      chat.agents.get_mut("Vera").unwrap().meta.context = ContextMode::Chat;
      assert_eq!(chat.agent_ask("Vera").unwrap().blocks.len(), 2);
      chat.kit(chat.agents.get("Vera"))
    };
    let call = async |tool: &str, args| kit.call(tool.into(), args, Default::default()).await;
    for scope in ["all", "chat", "notes", "facts", "agents", "summaries"] {
      let out = call("search", json!({"query":"quartz","scope":scope,"agent":"Warren"})).await;
      assert!(
        out.text.contains("ownonly") && !out.text.contains("mainonly") && !out.text.contains("peeronly"),
        "{}",
        out.text
      );
    }
    assert!(call("unfold", json!({"id":"Warren"})).await.fail);
    assert!(call("unfold", json!({"id":"Acorn"})).await.fail);
    assert!(
      call("unfold", json!({"id":0,"around":10}))
        .await
        .text
        .contains("ownonly")
    );
    assert!(call("remember", json!({})).await.fail);
    assert!(call("date", json!({"id":"Warren"})).await.fail);
    engine.lock().push(None, Kind::User, "main chat only");
    assert_eq!(call("date", json!({"id":1})).await.text, "No message 1.");
    assert_eq!(call("unfold", json!({"id":1})).await.text, "No message 1.");
    let hits = engine.search_tool(MAIN, &json!({"query":"quartz"}));
    assert!(
      hits.contains("mainonly") && !hits.contains("peeronly") && !hits.contains("ownonly"),
      "{hits}"
    );
    let hits = engine.search_tool(MAIN, &json!({"query":"quartz","scope":"agents","agent":"Warren"}));
    assert!(hits.contains("peeronly") && !hits.contains("ownonly"), "{hits}");
    assert!(engine.unfold(&json!({"id":"Vera"})).text.contains("ownonly"));
  }

  #[test]
  fn task_overrides_and_brief_default() {
    use serde_json::json;
    let task = Task::parse(&json!("review"), &json!({})).ok().unwrap();
    assert_eq!(task.meta.context, ContextMode::Brief);
    let task = Task::parse(
      &json!({"task":"review","name":"Warren","model":"specific","context":"brief"}),
      &json!({"model":"general","effort":"high","context":"chat"}),
    )
    .ok()
    .unwrap();
    assert_eq!(task.meta.model.name(), "specific");
    assert_eq!(task.meta.effort, Some(Effort::High));
    assert_eq!(task.meta.context, ContextMode::Brief);
    for name in ["main", "MAIN", "Acorn", "../other", ""] {
      assert!(Task::parse(&json!({"task":"review","name":name}), &json!({})).is_err());
    }
  }

  #[test]
  fn requested_model_defaults_to_configured_model_and_accepts_any_non_empty_id() {
    use serde_json::json;
    assert_eq!(
      requested_model(&Value::Null).ok(),
      Some(config::get().llm_model.clone())
    );
    assert_eq!(
      requested_model(&json!("deepseek-v4-pro")).ok(),
      Some(Model::new("deepseek-v4-pro"))
    );
    assert_eq!(requested_model(&json!("  gpt-5  ")).ok(), Some(Model::new("gpt-5")));
    assert!(requested_model(&json!("")).is_err());
    assert!(requested_model(&json!("   ")).is_err());
  }

  #[tokio::test]
  async fn subagents_default_to_the_configured_effort_unless_specified() {
    let dir = tempfile::tempdir().unwrap();
    let engine = crate::chat::tests::open(dir.path());
    let mut chat = engine.lock();
    let default_effort = config::get().llm_reasoning_effort;
    for (model, explicit, expected) in [
      (Model::default(), None, default_effort),
      (Model::new("deepseek-v4-pro"), None, default_effort),
      (Model::default(), Some(Effort::Medium), Effort::Medium),
    ] {
      let meta = AgentMeta {
        effort: explicit,
        model,
        ..Default::default()
      };
      let name = chat.mem.agent_new(None, &meta).unwrap();
      chat
        .agents
        .insert(name.clone(), Agent::new(&name, meta, View::default()));
      assert_eq!(chat.agent_ask(&name).unwrap().effort, expected);
    }
  }

  #[tokio::test]
  async fn handoff_restarts_an_agent_told_after_its_call_finished() {
    let dir = tempfile::tempdir().unwrap();
    let engine = crate::chat::tests::open(dir.path());
    let call = ai::Call::ended("old report");
    while !call.done.is_finished() {
      tokio::task::yield_now().await;
    }
    let name = {
      let mut chat = engine.lock();
      let name = chat.mem.agent_new(None, &AgentMeta::default()).unwrap();
      let mut agent = Agent::new(&name, AgentMeta::default(), View::default());
      agent.doing = Doing::Calling {
        call: call.handle.clone(),
        again: false,
      };
      chat.agents.insert(name.clone(), agent);
      name
    };
    engine.tell_agent(&name, "check the revised input").await;
    let run = engine.clone().run(name.clone(), call);
    // Drive the completion through handoff on this single-thread runtime.
    // The next request cannot run until we yield.
    assert!(futures_util::poll!(Box::pin(run)).is_pending());
    let chat = engine.lock();
    assert_eq!(chat.working(), std::slice::from_ref(&name));
    let ask = chat.agent_ask(&name).unwrap();
    assert!(ask.blocks.last().unwrap().text.contains("check the revised input"));
  }

  #[tokio::test]
  async fn a_starting_view_takes_unbuilt_messages_whole() {
    let dir = tempfile::tempdir().unwrap();
    let engine = crate::chat::tests::open(dir.path());
    let halt = CancellationToken::new();
    assert!(engine.view(&halt).await.is_ok());
    let mut png = Vec::new();
    image::RgbImage::new(1, 1)
      .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
      .unwrap();
    let image = memory::media_add(dir.path(), &png).unwrap();
    engine
      .lock()
      .mem
      .push(vec![memory::Msg {
        images: vec![image.clone()],
        ..memory::Msg::new(Kind::User, "current turn")
      }])
      .unwrap();
    let view = tokio::time::timeout(std::time::Duration::from_secs(1), engine.view(&halt))
      .await
      .unwrap()
      .unwrap();
    assert!(view.blocks.last().unwrap().text.contains("0+0|"));
    assert!(view.blocks.last().unwrap().text.contains("current turn"));
    assert!(
      view
        .blocks
        .last()
        .unwrap()
        .text
        .contains(&format!("[image docs/images/{image}]"))
    );
    {
      let mut chat = engine.lock();
      chat
        .agents
        .insert("Test".into(), Agent::new("Test", AgentMeta::default(), view));
      assert!(chat.agent_ask("Test").unwrap().imgs.is_empty());
    }
    halt.cancel();
    assert!(engine.view(&halt).await.is_err());
  }

  /// A call veils in what it sends the texts purged since its prompt was
  /// read (`Kit::purged`), each as given and as a fact's key holds it: one
  /// purged again too, but none purged before, so a message taken back
  /// (unpurge) is read by the calls after. An agent's veils those purged
  /// since its view was read.
  #[tokio::test]
  async fn a_call_veils_what_was_purged_since_its_prompt_was_read() {
    let test = "chat::agents::tests::a_call_veils_what_was_purged_since_its_prompt_was_read";
    if std::env::var_os("ACORN_TEST_VEILED").is_none() {
      let dir = tempfile::tempdir().unwrap();
      let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", test, "--nocapture"])
        .env("ACORN_TEST_VEILED", "1")
        .env("ACORN_DIR", dir.path())
        .env("ACORN_CHATS", dir.path().join("chats"))
        .output()
        .unwrap();
      assert!(
        out.status.success(),
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
      );
      return;
    }
    let dir = tempfile::tempdir().unwrap();
    let engine = super::super::tests::open(dir.path());
    let before = engine.lock().kit(None);
    assert!(before.purged().is_empty());
    let said = engine.lock().purge_text("Hunter Two 4242");
    assert!(said.contains("this call too"), "{said}");
    assert_eq!(before.purged(), ["Hunter Two 4242", "hunter two 4242"]);
    // a call built now reads what the purge left: it has nothing to veil
    let after = engine.lock().kit(None);
    assert!(after.purged().is_empty());
    let view = engine.view(&CancellationToken::new()).await.unwrap();
    engine.lock().purge_text("hunter-2-4242");
    engine.lock().purge_text("Hunter Two 4242");
    // purged again, a secret is not told again: each call veils it already
    let since = ["hunter-2-4242", "hunter-2-4242"];
    assert_eq!(after.purged(), since);
    assert_eq!(before.purged().len(), 4);
    let mut chat = engine.lock();
    let name = chat.mem.agent_new(None, &AgentMeta::default()).unwrap();
    chat
      .agents
      .insert(name.clone(), Agent::new(&name, AgentMeta::default(), view));
    let kit = chat.kit(chat.agents.get(&name));
    drop(chat);
    assert_eq!(kit.purged(), since, "though its call is built after them");
  }
}
