//! Memory
//! ======
//! The chat, kept forever, and the layered view every call sees. Sizes are
//! bytes of UTF-8. A message is logged in pages (`clip::CAP` characters,
//! PICS images).
//!
//! Over the messages grows a lazy binary tree: node (0,i) is message i (or the
//! line it was logged with) in at most `node_cap(0)` bytes, node (l,i) merges
//! (l-1,2i) and (l-1,2i+1) in at most `node_cap(l)` bytes (scaling gently with
//! level so deep summaries keep key entities and topics). A source that fits
//! (or a `tool` invocation) is summarized deterministically with zero LLM
//! calls; else a compaction call writes it (`compactor`). Upper merges (`l>0`)
//! are built lazily only when `view` approaches `high` or Overview demands
//! roots, cutting compaction calls roughly in half.
//!
//! Working memory stays smooth via a sticky hot verbatim tail (`hot_from`):
//! messages `hot_from..count` go whole to the model, and `hot_from` only
//! batch-advances when the tail crosses `HOT_HIGH` (down to `HOT_LOW`),
//! capped by already-built chat leaves so turns never block waiting for
//! summaries and both `<chat>` and `latest` stay KV-cache-friendly.
//!
//! Durable semantic memory (`notes`) auto-distills entity/topic notes from
//! substantive turns as they age past `hot_from`, indexed by Porter-stemmed
//! FTS5 alongside `msgs` and `nodes`.
//!
//! Files: chat.db (SQLite, WAL) holds `msgs`, `nodes`, `agents`, `state`,
//! `import_batch`, `looks`, `notes`, `held`, and FTS5 indexes (`search`,
//! `nodes_search`, `notes_search`). Images live in docs/images/ by hash.

mod images;
mod import;
mod notes;
mod pins;
mod plan;
mod purge;
mod search;
mod view;

pub use images::{IMAGES_ARE, image_add, image_for_model, image_kind, is_image, media_add, media_kind};
pub use notes::{DISTILL_PROMPT, Distill, NOTE_BATCH, NOTES_BUDGET, Note};
pub use pins::{PINS, head};
pub use plan::{Budget, BudgetReport, ContextPlan, PINNED_HEAD, PlanInput, Segment, format_pinned, format_recent};
pub use purge::{GRACE, erase, wipe};
pub use search::{CompiledQuery, Hit, KindFilter, SearchOpts, Sort, compile_fts};

use crate::clip;
use crate::effort::Effort;
use crate::model::Model;
use crate::{Img, Kind, Served, config, disk, names};
use anyhow::Result;
use chrono::{DateTime, Local, Utc};
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

// Constants
// =========

/// Base leaf node capacity in UTF-8 bytes.
pub const NODE: usize = 512;
/// Concurrent compaction jobs per side (kept moderate to avoid provider 429s).
pub const JOBS: usize = 10;
const BLOCK: usize = 4;

/// Sticky hot verbatim tail hysteresis bounds (bytes): turns keep recent
/// messages whole without shifting `hot_from` until `HOT_HIGH`, then advance
/// in one batch down to `HOT_LOW`.
pub const HOT_HIGH: usize = 48_000;
pub const HOT_LOW: usize = 16_000;

/// A request's images: 20 at full size, each IMAGE bytes at most; PIXELS,
/// the most decoded: a larger image goes as is.
pub const PICS: usize = 20;
const HOT_PICS: usize = PICS / 2;
const FIT: f64 = 1568.0;
const IMAGE: usize = 1 << 20;
const PIXELS: u64 = 1 << 28;

pub const WAIT: &str = "(not summarized yet: unfold it)";
/// A purged message's text.
pub const PURGED: &str = "(purged)";
const IMAGES: &str = "docs/images";
/// The chat's log in `msgs`; an agent's is its name.
pub const CHAT: &str = "";
/// A wipe owed: this file in the chat's dir.
const WIPE: &str = "chat.db.wipe";

/// Level-scaled byte cap: L0 = 512 B, L1 = 640 B, ..., L4 = 1024 B, L8+ = 1536 B.
/// Every binary merge still compresses by ~40-50% while preserving far more entities.
pub const fn node_cap(level: u32) -> usize {
  let clamped = if level > 8 { 8 } else { level };
  NODE + (clamped as usize) * 128
}

/// Target byte limit asked of the compactor for level `level` (leaving 25%
/// headroom so fast non-reasoning compactions land under `node_cap` on try 1).
pub const fn node_aim(level: u32) -> usize {
  node_cap(level) * 3 / 4
}

const SCHEMA: &str = "pragma journal_mode = wal; pragma synchronous = normal; pragma secure_delete = on;
create table if not exists msgs (log text not null, i integer not null, kind text not null, text text not null, date text not null,
    images text not null, imported integer not null, line text, more integer not null, size integer not null, primary key (log, i)) without rowid;
create table if not exists nodes (slot integer primary key, text text not null);
create table if not exists agents (name text primary key, effort text, model text, role text, instructions text, context text) without rowid;
create table if not exists state (id integer primary key check (id = 1), json text not null);
create table if not exists import_batch (id integer primary key check (id = 1), a integer not null, b integer not null,
    said integer not null, spent real not null, paused integer not null);
create table if not exists looks (at integer not null, tool text not null, hits integer not null);
create virtual table if not exists search using fts5 (log unindexed, i unindexed, text, tokenize='porter unicode61');
create trigger if not exists search_add after insert on msgs begin
    insert into search (log, i, text) values (new.log, new.i, new.text); end;
create trigger if not exists search_drop after delete on msgs begin
    delete from search where log = old.log and i = old.i; end;
create trigger if not exists search_change after update of text on msgs begin
    delete from search where log = old.log and i = old.i;
    insert into search (log, i, text) values (new.log, new.i, new.text); end;
create virtual table if not exists nodes_search using fts5 (slot unindexed, text, tokenize='porter unicode61');
create trigger if not exists nodes_search_add after insert on nodes begin
    insert into nodes_search (slot, text) values (new.slot, new.text); end;
create trigger if not exists nodes_search_drop after delete on nodes begin
    delete from nodes_search where slot = old.slot; end;
create trigger if not exists nodes_search_change after update of text on nodes begin
    delete from nodes_search where slot = old.slot;
    insert into nodes_search (slot, text) values (new.slot, new.text); end;";

/// The most hits a search gives.
pub const HITS: usize = 50;

/// A compaction's task, before its <input>: one message to compress
/// (level 0), or two lines to merge.
fn leaf_task(id: u64) -> String {
  let aim = node_aim(0);
  let words = aim / 8;
  format!(
    "Compress message {id} into ONE dense line under {aim} bytes (~{words} words).\nDrop greetings, pleasantries, filler, and anecdotes; keep every distinct topic, entity, name, number, ID, date, path, port, price, decision and rule verbatim in compact `topic: key values` style.\n<input>\n"
  )
}

fn merge_task(level: u32, a: &str, b: &str, id: u64, end: u64) -> String {
  let aim = node_aim(level);
  let words = aim / 8;
  format!(
    "Merge lines {a} and {b} (messages {id}..={end}) into ONE compact line STRICTLY UNDER {aim} bytes (~{words} words total).\nDrop greetings, welcome banners, filler, and backstory/reasons; compress EACH topic from BOTH lines into a terse `topic: exact values` note separated by `; ` (e.g. `deploy: fly kestrel-api ams /healthz; staging DB: staging-db.internal:5433 kestrel_staging`). Cover EVERY topic from BOTH halves so nothing at the end gets cut off.\n<input>\n"
  )
}

// Types
// =====

/// Node (l,i): the 2^l messages from i·2^l on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Part {
  pub l: u32,
  pub i: u64,
}

impl Part {
  pub const fn new(l: u32, i: u64) -> Part {
    Part { l, i }
  }

  pub fn leaf(i: u64) -> Part {
    Part { l: 0, i }
  }

  pub fn n(self) -> u64 {
    1 << self.l
  }

  /// Its key: nodes in order, each parent between its halves.
  pub fn slot(self) -> u64 {
    (2 * self.i + 1) * self.n() - 1
  }

  /// The node of a key.
  pub fn at(slot: u64) -> Part {
    let l = (slot + 1).trailing_zeros();
    Part::new(l, (slot + 1) >> (l + 1))
  }

  /// Its first and last message.
  pub fn span(self) -> (u64, u64) {
    let a = self.i * self.n();
    (a, a + self.n() - 1)
  }

  pub fn halves(self) -> Option<[Part; 2]> {
    (self.l > 0).then(|| [Part::new(self.l - 1, 2 * self.i), Part::new(self.l - 1, 2 * self.i + 1)])
  }

  pub fn up(self) -> Part {
    Part::new(self.l + 1, self.i >> 1)
  }

  /// Its unfold target, "id+n".
  pub fn name(self) -> String {
    format!("{}+{}", self.span().0, self.n())
  }

  /// The line of the n messages from id (n a power of two dividing id).
  pub fn of(id: u64, n: u64) -> Option<Part> {
    (n.is_power_of_two() && id.is_multiple_of(n)).then(|| Part::new(n.trailing_zeros(), id / n))
  }
}

/// A node and its text.
pub type Built = (Part, String);

/// A message (a page) as logged: its kind, text, date (ISO), images,
/// whether imported, its node (if written with it), whether it is logged
/// as one with the next, its index and size as models read it.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Root {
  pub kind: Kind,
  pub text: String,
  pub date: String,
  #[serde(default, skip_serializing_if = "Vec::is_empty")]
  pub images: Vec<String>,
  #[serde(default, skip_serializing_if = "std::ops::Not::not")]
  pub imported: bool,
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub line: Option<String>,
  #[serde(default, skip_serializing_if = "std::ops::Not::not")]
  pub more: bool,
  pub i: u64,
  pub size: usize,
}

impl Root {
  /// As models read it, tagged by its author and historical provenance:
  /// imported messages carry `[imported YYYY-MM-DD]` so old archives never
  /// masquerade as newer live turns.
  pub fn show(&self) -> String {
    let who = if self.imported && matches!(self.kind, Kind::Acorn | Kind::Tool) {
      "ai"
    } else {
      self.kind.as_str()
    };
    let origin = if self.imported {
      let day = self.date.get(..10).unwrap_or(&self.date);
      if day.is_empty() {
        " [imported]".to_string()
      } else {
        format!(" [imported {day}]")
      }
    } else {
      String::new()
    };
    let pics: String = self
      .images
      .iter()
      .map(|name| format!("\n[image docs/images/{name}]"))
      .collect();
    format!("{who}{origin}: {}{pics}", self.text)
  }

  /// Its date and time here, as "2026-10-26 14:03:05".
  pub fn when(&self) -> String {
    local_time(&self.date)
  }
}

/// A message to log: a Root but its index and size; no date: now.
#[derive(Clone, Debug)]
pub struct Msg {
  pub kind: Kind,
  pub text: String,
  pub date: Option<String>,
  pub images: Vec<String>,
  pub imported: bool,
  pub line: Option<String>,
  pub more: bool,
}

impl Msg {
  pub fn new(kind: Kind, text: impl Into<String>) -> Msg {
    Msg {
      kind,
      text: text.into(),
      date: None,
      images: Vec::new(),
      imported: false,
      line: None,
      more: false,
    }
  }
}

/// A view: its lines, the bytes of those built, a batch under way, the
/// bytes past which it merges to half.
#[derive(Clone, Debug, Default)]
pub struct View {
  pub parts: Vec<Part>,
  pub size: usize,
  pub batch: bool,
  pub high: usize,
}

impl View {
  /// The message after its last line.
  pub fn end(&self) -> u64 {
    self.parts.last().map_or(0, |p| p.span().1 + 1)
  }

  /// The index of its line holding message id (past its end: its length).
  pub fn cover(&self, id: u64) -> usize {
    self.parts.partition_point(|p| p.span().1 < id)
  }
}

/// The unchanged lines before `end`, and the children needed if it cuts
/// through a line. Only the latter can be below the in-memory view.
pub(crate) fn prefix(parts: &[Part], end: u64) -> (&[Part], impl Iterator<Item = Part>) {
  let cut = parts.partition_point(|p| p.span().1 < end);
  let start = parts.get(cut).map_or(end, |p| p.span().0);
  (&parts[..cut], tiles(start, end))
}

#[derive(Serialize, Deserialize, Default)]
struct Kept {
  parts: Vec<(u32, u64)>,
  #[serde(default)]
  batch: bool,
}

/// What ran: the chat's turn, the agents at work.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Work {
  #[serde(default)]
  pub turn: bool,
  #[serde(default)]
  pub agents: Vec<String>,
}

/// The state row: the chat's view, sticky hot tail cursor, note distiller
/// cursor, pins and work.
#[derive(Serialize, Deserialize, Default)]
struct Saved {
  view: Kept,
  #[serde(default)]
  hot_from: u64,
  #[serde(default)]
  notes_cursor: u64,
  #[serde(default)]
  pins: Vec<u64>,
  #[serde(default)]
  work: Work,
}

/// Which compaction queue a node belongs to: the live chat or a background import.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub enum Side {
  Chat = 0,
  Import = 1,
}

impl Side {
  const ALL: [Side; 2] = [Side::Chat, Side::Import];

  fn idx(self) -> usize {
    self as usize
  }
}

/// Explicit lifecycle state for background compaction and note distillation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Compaction {
  /// Both live chat and background import compactions run.
  #[default]
  Running,
  /// Live chat compactions run; background import compactions are paused.
  ImportsPaused,
  /// Shutting down; no new compactions or distillations start.
  Stopped,
}

impl Compaction {
  pub fn is_stopped(self) -> bool {
    matches!(self, Self::Stopped)
  }

  pub fn imports_paused(self) -> bool {
    matches!(self, Self::ImportsPaused)
  }

  pub fn allows(self, side: Side) -> bool {
    match self {
      Self::Running => true,
      Self::ImportsPaused => side == Side::Chat,
      Self::Stopped => false,
    }
  }

  pub fn set_imports_paused(&mut self, paused: bool) {
    if !self.is_stopped() {
      *self = if paused { Self::ImportsPaused } else { Self::Running };
    }
  }

  pub fn stop(&mut self) {
    *self = Self::Stopped;
  }
}

/// The chat's memory.
pub struct Memory {
  pub dir: PathBuf,
  pub db: Connection,
  pub count: u64,
  pub open: u64,
  /// Sticky start of the hot verbatim tail (`hot_from..count`).
  pub hot_from: u64,
  /// Message index up to which durable memory notes have been distilled.
  pub notes_cursor: u64,
  /// Explicit state machine for background note distillation.
  pub distill: Distill,
  pub(crate) pins: Vec<u64>,
  pub work: Work,
  nodes: HashMap<u64, String>,
  agents: HashMap<String, u64>,
  pub view: View,
  /// Upper-level node slots explicitly demanded (by view pressure or Overview).
  demanded: HashSet<u64>,
  ready: [Vec<BTreeSet<u64>>; 2],
  pub busy: HashMap<u64, Side>,
  sides: HashMap<u64, Side>,
  pub compaction: Compaction,
  pub made: Vec<Part>,
  pub fitted: bool,
  pub age: u64,
  pub purged: u64,
  pub wiped: u64,
  pub wipe: Wipe,
}

/// A wipe of chat.db's purged bytes: none running, one running, or one
/// that failed (none runs again till Acorn starts).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wipe {
  Idle,
  Running,
  Stuck,
}

// Memory
// ======

use crate::roles::ContextMode;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AgentMeta {
  pub effort: Option<Effort>,
  pub model: Model,
  pub role: Option<String>,
  pub instructions: String,
  pub context: ContextMode,
}

impl Memory {
  pub fn load(dir: &Path) -> Result<Memory> {
    fs::create_dir_all(dir)?;
    let db = Connection::open(dir.join("chat.db"))?;
    // only a wipe holds it up (no other process opens it): wait it out
    db.busy_timeout(std::time::Duration::from_secs(600))?;
    db.execute_batch(SCHEMA)?;
    let columns = db
      .prepare("pragma table_info(agents)")?
      .query_map([], |r| r.get::<_, String>(1))?
      .collect::<rusqlite::Result<Vec<_>>>()?;
    for col in ["role", "instructions", "context"] {
      if !columns.iter().any(|c| c == col) {
        db.execute(&format!("alter table agents add column {col} text"), [])?;
      }
    }
    purge::tables(&db)?;
    notes::tables(&db)?;
    let saved = saved(&db);
    let mut mem = Memory {
      dir: dir.to_path_buf(),
      db,
      count: 0,
      open: 0,
      hot_from: 0,
      notes_cursor: 0,
      distill: Distill::Idle,
      pins: Vec::new(),
      work: Work::default(),
      nodes: HashMap::new(),
      agents: HashMap::new(),
      view: View {
        high: config::get().view,
        ..View::default()
      },
      demanded: HashSet::new(),
      ready: [Vec::new(), Vec::new()],
      busy: HashMap::new(),
      sides: HashMap::new(),
      compaction: Compaction::Running,
      made: Vec::new(),
      fitted: false,
      age: 0,
      purged: u64::from(dir.join(WIPE).exists()),
      wiped: 0,
      wipe: Wipe::Idle,
    };
    if let Some(s) = &saved {
      mem.hot_from = s.hot_from;
      mem.notes_cursor = s.notes_cursor;
      mem.pins.clone_from(&s.pins);
      mem.work.clone_from(&s.work);
    }
    mem.count = mem
      .db
      .query_row("select coalesce(max(i) + 1, 0) from msgs where log = ''", [], |r| {
        r.get(0)
      })?;
    while mem.count > 0 && mem.message(mem.count - 1).is_some_and(|m| m.more) {
      mem.count -= 1;
    }
    mem
      .db
      .execute("delete from msgs where log = '' and i >= ?", [mem.count])?;
    mem.hot_from = mem.hot_from.min(mem.count);
    mem.notes_cursor = mem.notes_cursor.min(mem.count);
    mem.view = mem.opened(mem.view.high, mem.count, saved.as_ref().map(|s| &s.view));
    // Queue only missing leaves on load; upper merges are demanded lazily by `fit`.
    for i in 0..mem.count {
      let leaf = Part::leaf(i);
      if !mem.built(leaf) && mem.node(leaf).is_none() {
        mem.ready(leaf, true);
      }
    }
    mem.fit(false);
    mem.save()?;
    Ok(mem)
  }

  /// A view up to `end` as kept (none: the highest nodes built), caching
  /// every built node met.
  fn opened(&mut self, high: usize, end: u64, kept: Option<&Kept>) -> View {
    let keys: Option<HashSet<u64>> = kept.map(|k| k.parts.iter().map(|&(l, i)| Part::new(l, i).slot()).collect());
    let parts: Vec<Part> = roots(self.count)
      .into_iter()
      .flat_map(|p| self.down(p, keys.as_ref()))
      .filter(|p| p.span().1 < end)
      .collect();
    let size = parts.iter().map(|&p| self.size(p)).sum();
    View {
      parts,
      size,
      batch: kept.is_some_and(|k| k.batch),
      high,
    }
  }

  /// The state row, written over.
  pub fn save(&self) -> Result<()> {
    let kept = |v: &View| Kept {
      parts: v.parts.iter().map(|p| (p.l, p.i)).collect(),
      batch: v.batch,
    };
    let saved = Saved {
      view: kept(&self.view),
      hot_from: self.hot_from,
      notes_cursor: self.notes_cursor,
      pins: self.pins.clone(),
      work: self.work.clone(),
    };
    self.db.execute(
      "insert or replace into state values (1, ?)",
      [serde_json::to_string(&saved)?],
    )?;
    Ok(())
  }

  // Logs
  // ----

  /// Message i of a log (CHAT, or an agent's); None: none.
  fn read(&self, log: &str, i: u64) -> Option<Root> {
    let mut q = self
      .db
      .prepare_cached("select * from msgs where log = ? and i = ?")
      .ok()?;
    q.query_row(params![log, i], from_row).optional().unwrap_or_else(|err| {
      eprintln!("memory: message {i}: {err}");
      None
    })
  }

  /// Messages appended to a log, in one transaction.
  fn log(&mut self, log: &str, roots: &[Root]) -> Result<()> {
    let tx = self.db.transaction()?;
    {
      let mut q = tx.prepare_cached("insert into msgs values (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)")?;
      for r in roots {
        let images = serde_json::to_string(&r.images)?;
        q.execute(params![
          log,
          r.i,
          r.kind.as_str(),
          r.text,
          r.date,
          images,
          r.imported,
          r.line,
          r.more,
          r.size
        ])?;
      }
    }
    tx.commit()?;
    Ok(())
  }

  // Messages
  // --------

  /// Message i; None: none.
  pub fn message(&self, i: u64) -> Option<Root> {
    if i < self.count { self.read(CHAT, i) } else { None }
  }

  /// The pages logged; those `more` stay open, past the count, till one
  /// that isn't. The caller pumps the compactor.
  pub fn push(&mut self, msgs: Vec<Msg>) -> Result<Vec<Root>> {
    let base = self.count + self.open;
    let roots: Vec<Root> = msgs
      .into_iter()
      .flat_map(pages)
      .enumerate()
      .map(|(k, m)| root(base + k as u64, m))
      .collect();
    let done = roots.iter().rposition(|r| !r.more).map_or(0, |k| k + 1);
    let ids = if done == 0 { 0 } else { self.open + done as u64 };
    self.log(CHAT, &roots)?;
    self.open = self.open + roots.len() as u64 - ids;
    self.publish(ids);
    Ok(roots)
  }

  fn publish(&mut self, ids: u64) {
    let from = self.count;
    self.count += ids;
    for i in from..self.count {
      self.ready(Part::leaf(i), true);
    }
    self.fit(true);
  }

  /// The first message, from `from` on, from which those to the end go
  /// whole in a call: within `self.view.high` bytes and `PICS` images (the
  /// last always).
  pub fn whole(&self, from: u64) -> u64 {
    let high = self.view.high;
    let (mut size, mut pics) = (0, 0);
    let mut k = self.count;
    while k > from {
      let Some(root) = self.message(k - 1) else { break };
      size += root.size;
      pics += root.images.len();
      if k < self.count && (size > high || pics > PICS) {
        return k;
      }
      k -= 1;
    }
    k
  }

  /// Hysteresis bounds for the sticky hot verbatim tail (`(low, high)` bytes).
  fn hot_bounds(&self) -> (usize, usize) {
    let high = HOT_HIGH.min(self.view.high / 4).max(2048);
    let low = HOT_LOW.min(high / 2).max(1024);
    (low, high)
  }

  /// Sticky hot verbatim tail cursor for a turn whose new messages start at
  /// `before` (`before <= count`). Keeps `hot_from` stationary while the
  /// prior verbatim tail stays within `HOT_HIGH` / `HOT_PICS` (giving ~100%
  /// KV-cache reuse across turns), then advances in one batch down to
  /// `HOT_LOW` (snapping to turn boundaries, capped by already-built chat
  /// leaves so turns never stall on background compaction unless the total
  /// tail exceeds the hard `view.high` / `PICS` ceiling).
  pub fn advance_hot(&mut self, before: u64) -> u64 {
    let before = before.min(self.count);
    let mut cur = self.hot_from.min(before);
    // Hard safety ceiling: total tail `cur..count` must fit in `view.high` & `PICS`.
    let hard = self.whole(cur);
    if hard > cur {
      self.hot_from = hard;
      let _ = self.save();
      return self.hot_from;
    }
    let (hot_low, hot_high) = self.hot_bounds();
    let (mut prior_bytes, mut prior_pics) = (0usize, 0usize);
    for i in cur..before {
      if let Some(m) = self.message(i) {
        prior_bytes += m.size;
        prior_pics += m.images.len();
      }
    }
    if prior_bytes <= hot_high && prior_pics <= HOT_PICS {
      if cur != self.hot_from {
        self.hot_from = cur;
        let _ = self.save();
      }
      return cur;
    }
    // Batch advance: walk backward from `before` keeping ~`hot_low` bytes & `HOT_PICS / 2` images.
    let (mut keep_bytes, mut keep_pics) = (0usize, 0usize);
    let mut target = before;
    while target > cur {
      let Some(m) = self.message(target - 1) else { break };
      if target < before && (keep_bytes + m.size > hot_low || keep_pics + m.images.len() > HOT_PICS / 2) {
        break;
      }
      keep_bytes += m.size;
      keep_pics += m.images.len();
      target -= 1;
    }
    // Snap slightly backward to a user/work turn boundary if it stays within 1.5x hot_low.
    let snap_cap = hot_low + hot_low / 2;
    let mut snapped = target;
    let mut snap_bytes = keep_bytes;
    while snapped > cur {
      let Some(m) = self.message(snapped) else { break };
      if matches!(m.kind, Kind::User | Kind::Work) {
        break;
      }
      let Some(prev) = self.message(snapped - 1) else { break };
      if snap_bytes + prev.size > snap_cap {
        break;
      }
      snap_bytes += prev.size;
      snapped -= 1;
    }
    if snapped > cur
      && self
        .message(snapped)
        .is_some_and(|m| matches!(m.kind, Kind::User | Kind::Work))
    {
      target = snapped;
    }
    // Only advance over chat leaves already summarized so turns never block waiting.
    let ready = self.first(0, Side::Chat);
    let next = target.min(ready);
    if next > cur {
      cur = next;
    }
    if cur != self.hot_from {
      self.hot_from = cur;
      let _ = self.save();
    }
    cur
  }

  /// The pages [a, b) of a message as a model gets them: one text, their
  /// images.
  pub fn say(&self, a: u64, b: u64) -> crate::Say {
    let mut say = crate::Say::default();
    for id in a..b {
      if let Some(root) = self.message(id) {
        say.text.push_str(&root.text);
      }
      say.imgs.extend(self.images(id));
    }
    say
  }

  // Tree
  // ----

  pub fn built(&self, part: Part) -> bool {
    self.nodes.contains_key(&part.slot())
  }

  /// Node (l,i)'s text, kept or from chat.db; None: not built.
  pub fn node(&self, part: Part) -> Option<String> {
    if let Some(text) = self.nodes.get(&part.slot()) {
      return Some(text.clone());
    }
    let mut q = self.db.prepare_cached("select text from nodes where slot = ?").ok()?;
    q.query_row([part.slot()], |r| r.get(0))
      .optional()
      .unwrap_or_else(|err| {
        eprintln!("memory: node {}/{}: {err}", part.l, part.i);
        None
      })
  }

  /// The view under `part`, down from it, keeping the built nodes met:
  /// the nodes of `keys` built (none: any built), or messages.
  fn down(&mut self, part: Part, keys: Option<&HashSet<u64>>) -> Vec<Part> {
    let text = self.node(part);
    let built = text.is_some();
    if let Some(text) = text {
      self.nodes.insert(part.slot(), text);
    }
    match part.halves() {
      Some(halves) if !(built && keys.is_none_or(|k| k.contains(&part.slot()))) => {
        halves.into_iter().flat_map(|h| self.down(h, keys)).collect()
      }
      _ => vec![part],
    }
  }

  /// What a node is made of: its message (its line, if logged with one),
  /// or its halves' lines; None: not all built.
  pub fn source(&self, part: Part) -> Option<String> {
    match part.halves() {
      None => self.message(part.i).map(|r| r.line.clone().unwrap_or_else(|| r.show())),
      Some([a, b]) => Some(format!("{}\n{}", flat(&self.node(a)?), flat(&self.node(b)?))),
    }
  }

  fn is_tool_leaf(&self, id: u64) -> bool {
    self
      .message(id)
      .is_some_and(|m| m.kind == Kind::Tool && m.line.is_none())
  }

  /// The message of the (k+1)th node not built of a side at level 0, else the count.
  pub fn first(&self, k: usize, side: Side) -> u64 {
    self.ready[side.idx()]
      .first()
      .and_then(|q| q.iter().nth(k))
      .copied()
      .unwrap_or(self.count)
  }

  /// A node ready (on), or no more (built).
  fn ready(&mut self, part: Part, on: bool) {
    let side = self.side(part);
    let levels = &mut self.ready[side.idx()];
    if levels.len() <= part.l as usize {
      levels.resize(part.l as usize + 1, BTreeSet::new());
    }
    let queue = &mut levels[part.l as usize];
    if on {
      queue.insert(part.i);
    } else {
      queue.remove(&part.i);
    }
  }

  /// Demand that `part` (and any unbuilt subtree under it) be built lazily.
  pub fn demand(&mut self, part: Part) {
    if self.built(part) {
      return;
    }
    if let Some(text) = self.node(part) {
      self.nodes.insert(part.slot(), text);
      return;
    }
    let Some([a, b]) = part.halves() else {
      self.ready(part, true);
      return;
    };
    self.demanded.insert(part.slot());
    self.demand(a);
    self.demand(b);
    if self.built(a) && self.built(b) {
      self.ready(part, true);
    }
  }

  /// Demand the tree's top roots (used by UI Overview and full-tree benchmarks).
  pub fn demand_roots(&mut self) {
    for part in roots(self.count) {
      self.demand(part);
    }
  }

  /// A node's side: `Side::Import` if its last message is imported, else `Side::Chat`.
  pub fn side(&mut self, part: Part) -> Side {
    let last = part.span().1;
    if let Some(&side) = self.sides.get(&last) {
      return side;
    }
    let side = if self.message(last).is_some_and(|m| m.imported) {
      Side::Import
    } else {
      Side::Chat
    };
    self.sides.insert(last, side);
    side
  }

  /// What node (l,i)'s summary serves: an import, or the chat.
  pub fn served(&mut self, part: Part) -> Served {
    match self.side(part) {
      Side::Import => Served::Import,
      Side::Chat => Served::Compactor,
    }
  }

  /// Of each side not held, the nodes ready up to its JOBS-th leaf not
  /// built, in the order the messages came (`ctx`; at a tie, a merge
  /// first), while JOBS run: those whose source fits (or deterministic tool
  /// leaves) are built at once, and the rest take a call (marked busy).
  pub fn starts(&mut self) -> (Vec<Built>, Vec<Built>) {
    let (mut free, mut jobs) = (Vec::new(), Vec::new());
    for side in Side::ALL {
      if !self.compaction.allows(side) {
        continue;
      }
      let end = self.first(JOBS - 1, side);
      let mut next: Vec<Part> = Vec::new();
      for (l, queue) in self.ready[side.idx()].iter().enumerate() {
        next.extend(
          queue
            .iter()
            .map(|&i| Part::new(l as u32, i))
            .take_while(|p| p.span().1 <= end),
        );
      }
      next.sort_by(|a, b| a.span().1.cmp(&b.span().1).then(b.l.cmp(&a.l)));
      for part in next {
        if !self.compaction.allows(side) || self.running(side) >= JOBS {
          break;
        }
        if self.busy.contains_key(&part.slot()) {
          continue;
        }
        let cap = node_cap(part.l);
        match self.source(part) {
          Some(text) if text.len() <= cap => free.push((part, text)),
          Some(text) if part.l == 0 && self.is_tool_leaf(part.i) => free.push((part, compact_tool(&text))),
          Some(text) => {
            self.busy.insert(part.slot(), side);
            jobs.push((part, text));
          }
          None => {}
        }
      }
    }
    (free, jobs)
  }

  /// How many nodes of a side build.
  pub fn running(&self, side: Side) -> usize {
    self.busy.values().filter(|&&s| s == side).count()
  }

  /// Nodes built: logged in one write, kept. Upper merges are only queued
  /// when explicitly demanded (by view pressure or Overview).
  pub fn store(&mut self, parts: &[(Part, String)]) -> Result<()> {
    let tx = self.db.transaction()?;
    {
      let mut q = tx.prepare_cached("insert or replace into nodes values (?, ?)")?;
      for (part, text) in parts {
        let cap = node_cap(part.l);
        q.execute(params![part.slot(), cut_at(text, cap)])?;
      }
    }
    tx.commit()?;
    for (part, text) in parts {
      let cap = node_cap(part.l);
      let text = cut_at(text, cap);
      self.ready(*part, false);
      self.demanded.remove(&part.slot());
      let old = self.nodes.insert(part.slot(), text.to_owned()).map_or(0, |s| s.len());
      self.sides.remove(&part.span().1);
      if part.span().1 < self.view.end() {
        let k = self.view.cover(part.span().0);
        if self.view.parts.get(k) == Some(part) {
          self.view.size = self.view.size + text.len() - old;
        }
      }
    }
    for (part, _) in parts {
      let up = part.up();
      if self.demanded.contains(&up.slot()) && !self.built(up) {
        let sibling = Part::new(part.l, part.i ^ 1);
        if self.built(sibling) {
          self.ready(up, true);
        }
      }
    }
    self.made.extend(parts.iter().map(|(p, _)| *p));
    Ok(())
  }

  /// Node (l,i)'s task, before its `<input>`.
  pub fn task(part: Part) -> String {
    let (a, z) = part.span();
    if part.l == 0 {
      return leaf_task(a);
    }
    let n = part.n() / 2;
    merge_task(part.l, &format!("{a}+{n}"), &format!("{}+{n}", a + n), a, z)
  }

  // Agents
  // ------

  /// An agent's log, read whole; None: no such agent.
  pub fn agent(&self, name: &str) -> Option<Vec<Root>> {
    let known: bool = self
      .db
      .query_row("select exists (select 1 from agents where name = ?)", [name], |r| {
        r.get(0)
      })
      .ok()?;
    if !known {
      return None;
    }
    let mut q = self
      .db
      .prepare_cached("select * from msgs where log = ? order by i")
      .ok()?;
    let rows = q.query_map([name], from_row).ok()?;
    Some(rows.filter_map(Result::ok).collect())
  }

  /// The agents' names, in order.
  pub fn agent_names(&self) -> Vec<String> {
    let names = self
      .db
      .prepare("select name from agents order by name")
      .and_then(|mut q| q.query_map([], |r| r.get(0))?.collect());
    names.unwrap_or_default()
  }

  pub fn agent_new(&mut self, preferred: Option<&str>, meta: &AgentMeta) -> Result<String> {
    let preferred = preferred.or(meta.role.as_deref());
    if let Some(base) = preferred {
      anyhow::ensure!(crate::roles::valid_name(base), "Invalid freelancer name: {base}");
    }
    let mut suffix = 1;
    loop {
      let name = match preferred {
        Some(base) if suffix == 1 => base.into(),
        Some(base) => format!("{base}-{suffix}"),
        None => names::random(),
      };
      suffix += 1;
      let context = match meta.context {
        ContextMode::Brief => "brief",
        ContextMode::Chat => "chat",
      };
      let inserted = self.db.execute(
        "insert into agents (name, effort, model, role, instructions, context)
         select ?1, ?2, ?3, ?4, ?5, ?6
         where not exists (select 1 from agents where name = ?1 collate nocase)",
        params![
          name,
          meta.effort.map(Effort::as_str),
          meta.model.name(),
          meta.role,
          meta.instructions,
          context
        ],
      )?;
      if inserted == 1 {
        self.agents.insert(name.clone(), 0);
        return Ok(name);
      }
    }
  }

  /// An unfold or search, logged with what it found (`looks`).
  pub fn look(&self, tool: &str, hits: usize) {
    let row = params![crate::now_ms(), tool, hits as i64];
    if let Err(err) = self.db.execute("insert into looks values (?, ?, ?)", row) {
      eprintln!("memory: looks: {err}");
    }
  }

  pub fn agent_settings(&self, name: &str) -> AgentMeta {
    self
      .db
      .query_row(
        "select effort,model,role,instructions,context from agents where name=?",
        [name],
        |r| {
          Ok(AgentMeta {
            effort: r.get::<_, Option<String>>(0)?.as_deref().and_then(Effort::parse),
            model: r
              .get::<_, Option<String>>(1)?
              .as_deref()
              .and_then(Model::parse)
              .unwrap_or_else(|| config::get().llm_model.clone()),
            role: r.get(2)?,
            instructions: r.get::<_, Option<String>>(3)?.unwrap_or_default(),
            context: if r.get::<_, Option<String>>(4)?.as_deref() == Some("chat") {
              ContextMode::Chat
            } else {
              ContextMode::Brief
            },
          })
        },
      )
      .unwrap_or_default()
  }

  pub fn agent_unfold(&self, name: &str, id: u64, around: u64, at: usize) -> String {
    if name.is_empty() || self.read(name, id).is_none() {
      self.look("unfold", 0);
      return format!("No message {id}.");
    }
    let around = around.min(10);
    let rows: Vec<_> = (id.saturating_sub(around)..=id.saturating_add(around))
      .filter_map(|i| self.read(name, i))
      .collect();
    self.look("unfold", rows.len());
    crate::clip::page(&shown(&rows, usize::MAX), at)
  }

  pub fn agent_date(&self, name: &str, id: u64) -> String {
    (!name.is_empty())
      .then(|| self.read(name, id))
      .flatten()
      .map_or_else(|| format!("No message {id}."), |r| r.when())
  }

  /// A message to an agent's log: its length read once, then counted.
  pub fn agent_push(&mut self, name: &str, kind: Kind, text: &str) -> Result<u64> {
    let n = match self.agents.get(name) {
      Some(&n) => n,
      None => self
        .db
        .query_row("select count(*) from msgs where log = ?", [name], |r| r.get(0))?,
    };
    self.log(name, &[root(n, Msg::new(kind, text))])?;
    self.agents.insert(name.to_string(), n + 1);
    Ok(n)
  }

  pub fn agent_show(&self, name: &str) -> String {
    match self.agent(name) {
      Some(log) => shown(&log, usize::MAX),
      None => format!("No agent {name}."),
    }
  }

  /// An agent's log as its own calls read it: within half the view's HIGH
  /// bytes (`shown`), as it goes after the view the agent started from.
  pub fn agent_reads(&self, name: &str) -> String {
    shown(&self.agent(name).unwrap_or_default(), config::get().view / 2)
  }
}

// Helpers
// =======

/// Deterministic $0 summary for long `Kind::Tool` invocations: keeps the tool
/// name and compact argument preview within `NODE` bytes.
fn compact_tool(source: &str) -> String {
  let one = flat(source);
  if one.len() <= NODE {
    return one;
  }
  let suffix = format!(" … [{} B]", source.len());
  let head = cut_at(&one, NODE.saturating_sub(suffix.len()));
  format!("{head}{suffix}")
}

/// An agent's log, read within `most` bytes: past them, its oldest
/// entries over NODE bytes are cut to their first NODE (unfold shows them
/// whole), but the first two (what it is, its task). They are cut by half
/// of `most` at a time, so what a call caches of the log holds till the
/// next half. Entries of NODE bytes or under always stay.
fn shown(log: &[Root], most: usize) -> String {
  let step = (most / 2).max(1);
  let size: usize = log.iter().map(|r| r.text.len()).sum();
  let mut over = size.saturating_sub(most).div_ceil(step) * step;
  let entry = |(k, r): (usize, &Root)| {
    if over == 0 || k < 2 || r.text.len() <= NODE {
      return format!("{}|{}", r.i, r.show());
    }
    over = over.saturating_sub(r.text.len() - NODE);
    format!(
      "{}|{}: {}\n[cut to fit: the first {NODE} of its {} bytes]",
      r.i,
      r.kind.as_str(),
      cut(&r.text),
      r.text.len()
    )
  };
  log.iter().enumerate().map(entry).collect::<Vec<_>>().join("\n\n")
}

/// The state row; None: none, or unreadable.
fn saved(db: &Connection) -> Option<Saved> {
  let json: String = db
    .query_row("select json from state where id = 1", [], |r| r.get(0))
    .optional()
    .ok()??;
  serde_json::from_str(&json).ok()
}

/// A message from its row in `msgs`.
fn from_row(r: &Row) -> rusqlite::Result<Root> {
  let bad =
    |k, e: serde_json::Error| rusqlite::Error::FromSqlConversionFailure(k, rusqlite::types::Type::Text, e.into());
  let kind = serde_json::from_value(serde_json::Value::String(r.get(2)?)).map_err(|e| bad(2, e))?;
  let images = serde_json::from_str(&r.get::<_, String>(5)?).map_err(|e| bad(5, e))?;
  Ok(Root {
    i: r.get(1)?,
    kind,
    text: r.get(3)?,
    date: r.get(4)?,
    images,
    imported: r.get(6)?,
    line: r.get(7)?,
    more: r.get(8)?,
    size: r.get(9)?,
  })
}

/// Now, as logged: "2026-10-26T12:03:05.123Z".
pub fn iso_now() -> String {
  Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
}

/// An ISO date here, as "2026-10-26 14:03:05" ("" if not one).
pub fn local_time(iso: &str) -> String {
  DateTime::parse_from_rfc3339(iso).map_or_default(|d| d.with_timezone(&Local).format("%Y-%m-%d %H:%M:%S").to_string())
}

fn root(i: u64, msg: Msg) -> Root {
  let mut root = Root {
    kind: msg.kind,
    text: msg.text,
    date: msg.date.unwrap_or_else(iso_now),
    images: msg.images,
    imported: msg.imported,
    line: msg.line,
    more: msg.more,
    i,
    size: 0,
  };
  root.size = root.show().len();
  root
}

/// A message in pages: its text and images on the last pages (a call takes
/// them whole), its line on the first.
fn pages(msg: Msg) -> Vec<Msg> {
  let texts = clip::pages(&msg.text);
  let n = texts.len().max(msg.images.len().div_ceil(PICS));
  (0..n)
    .map(|k| {
      let end = msg.images.len().saturating_sub((n - 1 - k) * PICS);
      let text = (k + texts.len())
        .checked_sub(n)
        .and_then(|t| texts.get(t))
        .cloned()
        .unwrap_or_default();
      Msg {
        kind: msg.kind,
        text,
        date: msg.date.clone(),
        images: msg.images[end.saturating_sub(PICS)..end].to_vec(),
        imported: msg.imported,
        line: if k == 0 { msg.line.clone() } else { None },
        more: k < n - 1 || msg.more,
      }
    })
    .collect()
}

/// The tree's roots: a node per power of two in the count, largest first.
pub fn roots(count: u64) -> Vec<Part> {
  tiles(0, count).collect()
}

/// The fewest aligned tree nodes covering [start, end), in order.
pub(crate) fn tiles(mut start: u64, end: u64) -> impl Iterator<Item = Part> {
  std::iter::from_fn(move || {
    if start >= end {
      return None;
    }
    let level = start.trailing_zeros().min((end - start).ilog2());
    let part = Part::new(level, start >> level);
    start += part.n();
    Some(part)
  })
}

/// A text on one line: each run of whitespace holding a newline, a space.
pub fn flat(text: &str) -> String {
  if !text.contains('\n') {
    return text.to_string();
  }
  let mut out = String::with_capacity(text.len());
  let mut run = String::new();
  for c in text.chars() {
    if c.is_whitespace() {
      run.push(c);
      continue;
    }
    out.push_str(if run.contains('\n') { " " } else { &run });
    run.clear();
    out.push(c);
  }
  out.push_str(if run.contains('\n') { " " } else { &run });
  out
}

/// A text's first `cap` bytes, whole characters.
pub fn cut_at(text: &str, cap: usize) -> &str {
  &text[..text.floor_char_boundary(cap)]
}

/// A text's first NODE bytes, whole characters.
pub fn cut(text: &str) -> &str {
  cut_at(text, NODE)
}

/// What a line over `node_cap(level)` bytes is answered, and the bytes it
/// asks for now. Scales down proportionally (with a 50% safety floor) and
/// does not echo back the verbose attempt verbatim so the model rewrites
/// cleanly under cap while keeping every topic from both halves.
pub fn over(line: &str, asked: usize, level: u32) -> (String, usize) {
  let cap = node_cap(level);
  let aim = node_aim(level);
  let most = (asked * aim / line.len()).max(cap / 2).min(aim);
  let words = most / 8;
  let trim = line.len().saturating_sub(most);
  let said = format!(
    "Too long: your previous line was {len} bytes (hard limit {cap} bytes). Rewrite from <input> in ~{words} words (strictly under {most} bytes, ~{trim} bytes shorter). Strip ALL backstory, reasons, and filler; write terse `topic: exact values` items covering EVERY topic from BOTH halves equally.",
    len = line.len(),
  );
  (said, most)
}

pub fn line(part: Part, text: &str) -> String {
  format!("{}|{}", part.name(), flat(text))
}

#[cfg(test)]
mod tests {
  use super::{Memory, Msg, NODE, Part, node_aim, node_cap};
  use crate::Kind;

  #[test]
  fn node_caps_scale_with_level_and_leave_room_for_miscounting() {
    assert_eq!(node_cap(0), 512);
    assert_eq!(node_cap(1), 640);
    assert_eq!(node_cap(4), 1024);
    assert_eq!(node_cap(8), 1536);
    assert_eq!(node_cap(12), 1536);
    for l in 0..=8 {
      let task = Memory::task(Part::new(l, 0));
      assert!(task.contains(&format!("{} bytes", node_aim(l))), "{l}: {task}");
      assert!(node_aim(l) < node_cap(l));
    }
  }

  #[test]
  fn a_line_too_long_is_asked_for_less() {
    let (said, most) = super::over(&"é".repeat(320), 512, 0);
    assert_eq!(most, 307, "640 written for 512: 384 * 512 / 640");
    assert!(said.contains("640 bytes") && said.contains("under 307 bytes"));
    assert_eq!(super::over(&"x".repeat(520), most, 0).1, 256, "floor at half cap");
    assert_eq!(super::over(&"x".repeat(2000), 512, 0).1, 256, "far over: half cap");
  }

  #[test]
  fn tool_leaves_compact_deterministically_without_llm_jobs() {
    let dir = tempfile::tempdir().unwrap();
    let mut mem = Memory::load(dir.path()).unwrap();
    let big_tool = format!("luau {{\"code\":\"{}\"}}", "x".repeat(2000));
    mem.push(vec![Msg::new(Kind::Tool, big_tool)]).unwrap();
    let (free, jobs) = mem.starts();
    assert!(jobs.is_empty(), "tool leaves must not dispatch LLM jobs");
    assert_eq!(free.len(), 1);
    assert!(free[0].1.len() <= NODE);
    assert!(free[0].1.starts_with("tool: luau"));
  }

  #[test]
  fn hot_from_uses_hysteresis_and_never_advances_past_unbuilt_leaves() {
    let dir = tempfile::tempdir().unwrap();
    let mut mem = Memory::load(dir.path()).unwrap();
    mem.view.high = 16_000; // hot_high = 4000, hot_low = 2000
    for k in 0..5 {
      mem
        .push(vec![Msg::new(Kind::User, format!("msg {k}: {}", "a".repeat(700)))])
        .unwrap();
    }
    // Under hot_high (5 * ~715 = 3575 <= 4000): hot_from stays 0.
    assert_eq!(mem.advance_hot(5), 0);
    // Push two more -> exceeds hot_high (5005 > 4000), but leaves aren't built yet -> stays 0!
    for k in 5..7 {
      mem
        .push(vec![Msg::new(Kind::User, format!("msg {k}: {}", "a".repeat(700)))])
        .unwrap();
    }
    assert_eq!(mem.advance_hot(7), 0, "does not advance past unbuilt leaves");
    // Build leaves 0..7 -> now advances down to ~hot_low, keeping recent messages verbatim.
    let built: Vec<_> = (0..7).map(|i| (Part::leaf(i), format!("summary {i}"))).collect();
    mem.store(&built).unwrap();
    let hot = mem.advance_hot(7);
    assert!(hot > 0 && hot < 7, "hot={hot} should keep recent tail verbatim");
    // Subsequent small turn keeps hot_from pinned (no cache bust!).
    mem.push(vec![Msg::new(Kind::User, "short follow-up")]).unwrap();
    assert_eq!(mem.advance_hot(8), hot);
  }

  #[test]
  fn an_agents_log_is_read_within_bounds() {
    let dir = tempfile::tempdir().unwrap();
    let mut mem = Memory::load(dir.path()).unwrap();
    let name = mem.agent_new(None, &super::AgentMeta::default()).unwrap();
    let push = |mem: &mut Memory, kind, size: usize| mem.agent_push(&name, kind, &"x".repeat(size)).unwrap();
    push(&mut mem, Kind::User, 3000); // its task
    push(&mut mem, Kind::Acorn, 100);
    for _ in 0..6 {
      push(&mut mem, Kind::Tool, 10_000);
      push(&mut mem, Kind::Acorn, 100);
    }
    let read = |mem: &Memory, most| super::shown(&mem.agent(&name).unwrap(), most);
    let marks = |read: &str| -> Vec<bool> { read.split("\n\n").map(|e| e.contains("[cut to fit:")).collect() };
    let whole = mem.agent_show(&name);
    assert_eq!(read(&mem, 80_000), whole, "63700 bytes fit");
    let cut = read(&mem, 40_000);
    assert!(cut.len() <= 40_000, "{}", cut.len());
    let (t, f) = (true, false);
    assert_eq!(marks(&cut), [f, f, t, f, t, f, t, f, t, f, t, f, f, f]);
    let entries: Vec<&str> = cut.split("\n\n").collect();
    assert!(entries[2].ends_with("[cut to fit: the first 512 of its 10000 bytes]"));
    assert!(entries[0].len() > 3000, "its task is whole");
    push(&mut mem, Kind::Tool, 1000);
    push(&mut mem, Kind::Tool, 10_000);
    let more = read(&mem, 40_000);
    assert!(more.len() <= 40_000 && more.starts_with(&cut), "the log only grew");
    push(&mut mem, Kind::Tool, 10_000);
    let next = read(&mem, 40_000);
    assert!(next.len() <= 40_000, "{}", next.len());
    assert_eq!(marks(&next), [f, f, t, f, t, f, t, f, t, f, t, f, t, f, t, t, f]);
  }

  #[test]
  fn store_keeps_view_sizes_exact_on_overwrite_and_merged_parts() {
    let dir = tempfile::tempdir().unwrap();
    let mut mem = Memory::load(dir.path()).unwrap();
    mem
      .push(vec![Msg::new(Kind::User, "first"), Msg::new(Kind::Acorn, "second")])
      .unwrap();
    mem
      .store(&[(Part::new(0, 0), "alpha".into()), (Part::new(0, 1), "beta".into())])
      .unwrap();
    mem.fit(false);
    let exact = |mem: &Memory, parts: &[Part]| parts.iter().map(|&p| mem.size(p)).sum::<usize>();
    assert_eq!(mem.view.size, exact(&mem, &mem.view.parts));
    mem.store(&[(Part::new(0, 0), "longer-alpha".into())]).unwrap();
    assert_eq!(mem.view.size, exact(&mem, &mem.view.parts));
  }
}
