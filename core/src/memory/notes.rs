//! Notes
//! =====
//! Auto-consolidated durable memory notebook in `chat.db`: distilled in the
//! background from substantive conversation messages as they age out of the
//! hot verbatim tail (or every `NOTE_BATCH` substantive messages). Each note
//! belongs to a normalized `topic` key and carries its source message span
//! (`from_msg..=to_msg`) so updates supersede stale entries in place, `unfold`
//! reaches exact provenance, and `purge` cleanly erases notes derived from a
//! purged message or secret.

use super::search::{Hit, compile_fts};
use super::{HITS, Memory, PURGED, flat};
use crate::Kind;
use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, params};
use serde::Deserialize;

/// Maximum bytes of the Memory Notebook injected into a turn prompt.
pub const NOTES_BUDGET: usize = 12_000;
/// Minimum substantive messages before background distillation runs when
/// `hot_from` has not yet moved past `notes_cursor`.
pub const NOTE_BATCH: usize = 12;
/// Maximum substantive messages sent in a single distillation batch.
const MAX_BATCH_MSGS: usize = 24;
/// Maximum characters of one message sent to the distiller.
const DISTILL_MSG_CAP: usize = 2_400;

/// Explicit state machine for background note distillation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Distill {
  #[default]
  Idle,
  Running {
    from: u64,
    to: u64,
    age: u64,
  },
}

/// One distilled memory note stored in `chat.db`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Note {
  pub id: i64,
  pub topic: String,
  pub text: String,
  pub from_msg: u64,
  pub to_msg: u64,
}

pub(super) fn tables(db: &Connection) -> rusqlite::Result<()> {
  db.execute_batch(
    "create table if not exists notes (
       id integer primary key autoincrement,
       topic text not null unique,
       text text not null,
       from_msg integer not null,
       to_msg integer not null,
       refs text not null default '',
       at integer not null
     );
     create virtual table if not exists notes_search using fts5 (
       id unindexed, topic, text, tokenize='porter unicode61'
     );
     create trigger if not exists notes_search_add after insert on notes begin
       insert into notes_search (id, topic, text) values (new.id, new.topic, new.text);
     end;
     create trigger if not exists notes_search_drop after delete on notes begin
       delete from notes_search where id = old.id;
     end;
     create trigger if not exists notes_search_change after update of topic, text on notes begin
       delete from notes_search where id = old.id;
       insert into notes_search (id, topic, text) values (new.id, new.topic, new.text);
     end;",
  )
}

/// Normalize a topic key: lowercase, collapse whitespace, and strip any stray
/// bracketed message-reference suffixes (`[m28]`, `[#1..5]`) the distiller may
/// echo from `<existing_notes>` so updates always supersede in place.
fn topic_key(raw: &str) -> String {
  let mut cleaned = String::with_capacity(raw.len());
  let mut rest = raw;
  while let Some(open) = rest.find('[') {
    cleaned.push_str(&rest[..open]);
    let after = &rest[open + 1..];
    if let Some(close) = after.find(']') {
      let inner = after[..close].trim();
      let is_msg_ref = inner
        .strip_prefix(['m', 'M', '#'])
        .is_some_and(|s| s.chars().next().is_some_and(|c| c.is_ascii_digit()));
      if !is_msg_ref {
        cleaned.push('[');
        cleaned.push_str(&after[..=close]);
      }
      rest = &after[close + 1..];
    } else {
      cleaned.push_str(&rest[open..]);
      rest = "";
      break;
    }
  }
  cleaned.push_str(rest);
  cleaned.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase()
}

/// Whether a message carries conversational substance worth distilling
/// (excludes noisy raw tool calls and purged placeholders).
fn substantive(kind: Kind, text: &str) -> bool {
  matches!(kind, Kind::User | Kind::Acorn | Kind::Work | Kind::Note) && !text.trim().is_empty() && text != PURGED
}

#[derive(Deserialize)]
struct DistillItem {
  topic: String,
  #[serde(default)]
  text: String,
  #[serde(default)]
  msg: Option<u64>,
  #[serde(default)]
  delete: bool,
}

impl Memory {
  /// Next message span `[from, to)` ready for background note distillation,
  /// or `None` if already running, done, or below threshold.
  /// When `force` is true, distills any pending substantive messages immediately.
  pub fn next_distill(&self, force: bool) -> Option<(u64, u64)> {
    if self.compaction.is_stopped() || !matches!(self.distill, Distill::Idle) {
      return None;
    }
    let start = self.notes_cursor.min(self.count);
    let cap_end = if force {
      self.count
    } else if self.hot_from > start {
      self.hot_from.min(self.count)
    } else {
      self.count
    };
    if start >= cap_end {
      return None;
    }
    let mut substantive_count = 0usize;
    let mut end = start;
    for i in start..cap_end {
      end = i + 1;
      if let Some(m) = self.message(i)
        && !m.imported
        && substantive(m.kind, &m.text)
      {
        substantive_count += 1;
        if substantive_count >= MAX_BATCH_MSGS {
          break;
        }
      }
    }
    if substantive_count == 0 {
      return None;
    }
    if force || self.hot_from > start || substantive_count >= NOTE_BATCH {
      Some((start, end))
    } else {
      None
    }
  }

  /// Build the compact input payload for distilling messages `[from, to)`
  /// alongside existing topics so corrections supersede cleanly.
  pub fn distill_input(&self, from: u64, to: u64) -> Option<String> {
    let mut msgs = String::new();
    for i in from..to.min(self.count) {
      let Some(m) = self.message(i) else { continue };
      if m.imported || !substantive(m.kind, &m.text) {
        continue;
      }
      let body = crate::clip::head(&m.text, DISTILL_MSG_CAP);
      msgs.push_str(&format!("[m{i} {}] {}\n", m.when(), flat(body)));
    }
    if msgs.is_empty() {
      return None;
    }
    let existing = self.all_notes();
    let mut prompt = String::new();
    if !existing.is_empty() {
      prompt.push_str("<existing_notes>\n");
      for n in existing.iter().rev().take(60).rev() {
        prompt.push_str(&format!(
          "- topic=\"{}\" (last msg {}): {}\n",
          n.topic, n.to_msg, n.text
        ));
      }
      prompt.push_str("</existing_notes>\n\n");
    }
    prompt.push_str("<messages>\n");
    prompt.push_str(&msgs);
    prompt.push_str("</messages>\n");
    Some(prompt)
  }

  /// Apply a JSON array returned by the distiller, advancing `notes_cursor`
  /// to `to`. Tolerates markdown code fences around the JSON array.
  pub fn apply_distill(&mut self, from: u64, to: u64, raw: &str) -> Result<usize> {
    let json = extract_json_array(raw);
    let items: Vec<DistillItem> = serde_json::from_str(json).unwrap_or_default();
    let now = crate::now_ms();
    let mut applied = 0usize;
    let tx = self.db.transaction()?;
    for item in items {
      let topic = topic_key(&item.topic);
      if topic.is_empty() {
        continue;
      }
      if item.delete {
        tx.execute("delete from notes where topic = ?", [&topic])?;
        applied += 1;
        continue;
      }
      let text = flat(item.text.trim());
      if text.is_empty() {
        continue;
      }
      let explicit_msg = item.msg.filter(|&id| id >= from && id < to);
      let msg_id = explicit_msg.unwrap_or_else(|| to.saturating_sub(1));
      let existing: Option<(u64, String)> = tx
        .query_row("select from_msg, refs from notes where topic = ?", [&topic], |r| {
          Ok((r.get(0)?, r.get(1)?))
        })
        .optional()?;
      let from_msg = existing.as_ref().map_or(msg_id, |(prev, _)| (*prev).min(msg_id));
      let to_msg = msg_id;
      let refs = match (existing, explicit_msg) {
        (Some((_, mut prev_refs)), Some(id)) => {
          let token = format!(",{id},");
          if !prev_refs.is_empty() && !prev_refs.contains(&token) {
            prev_refs.push_str(&format!("{id},"));
          }
          prev_refs
        }
        (None, Some(id)) => format!(",{id},"),
        // No explicit msg provenance: fall back to span matching on purge.
        (_, None) => String::new(),
      };
      tx.execute(
        "insert into notes (topic, text, from_msg, to_msg, refs, at) values (?1, ?2, ?3, ?4, ?5, ?6)
         on conflict(topic) do update set text = excluded.text, from_msg = excluded.from_msg, to_msg = excluded.to_msg, refs = excluded.refs, at = excluded.at",
        params![topic, text, from_msg, to_msg, refs, now],
      )?;
      applied += 1;
    }
    tx.commit()?;
    if to > self.notes_cursor {
      self.notes_cursor = to;
      self.save()?;
    }
    Ok(applied)
  }

  /// All stored notes, oldest updated first.
  pub fn all_notes(&self) -> Vec<Note> {
    self
      .db
      .prepare_cached("select id, topic, text, from_msg, to_msg from notes order by at asc, id asc")
      .and_then(|mut q| {
        q.query_map([], |r| {
          Ok(Note {
            id: r.get(0)?,
            topic: r.get(1)?,
            text: r.get(2)?,
            from_msg: r.get(3)?,
            to_msg: r.get(4)?,
          })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()
      })
      .unwrap_or_default()
  }

  /// Render the Memory Notebook block for injection right after `<chat>`
  /// (so updates never invalidate `<chat>`'s KV cache).
  pub fn notes_prompt(&self) -> Option<crate::Block> {
    let notes = self.all_notes();
    if notes.is_empty() {
      return None;
    }
    let lines: Vec<String> = notes
      .iter()
      .map(|n| {
        let span = if n.from_msg == n.to_msg {
          format!("m{}", n.to_msg)
        } else {
          format!("m{}-{}", n.from_msg, n.to_msg)
        };
        format!("[{span}] {}: {}\n", n.topic, n.text)
      })
      .collect();
    let mut size = 0usize;
    let from = lines
      .iter()
      .rposition(|l| {
        size += l.len();
        size > NOTES_BUDGET
      })
      .map_or(0, |k| k + 1);
    let older = if from == 0 {
      String::new()
    } else {
      format!("({from} older notes are not shown; use search(query, scope=\"notes\") to find them.)\n")
    };
    Some(crate::Block::new(
      format!(
        "Memory notebook (auto-distilled durable facts, entities and decisions from this chat; [mID] links to the source message for unfold):\n{older}{}\n",
        lines[from..].concat()
      ),
      false,
    ))
  }

  /// Search auto-distilled memory notes using FTS5 Porter stemming + BM25 OR-fallback.
  pub fn search_notes(&self, query: &str, limit: usize) -> Vec<Hit> {
    let Some(compiled) = compile_fts(query) else {
      return Vec::new();
    };
    let limit = limit.clamp(1, HITS);
    let run = |fts: &str| -> Vec<Hit> {
      let sql = "select n.topic, n.text, n.from_msg, n.to_msg
                 from notes_search ns
                 join notes n on n.id = ns.id
                 where notes_search match ?1
                 order by bm25(notes_search), n.at desc
                 limit ?2";
      self
        .db
        .prepare_cached(sql)
        .and_then(|mut q| {
          q.query_map(params![fts, limit], |r| {
            let topic: String = r.get(0)?;
            let text: String = r.get(1)?;
            let from_msg: u64 = r.get(2)?;
            let to_msg: u64 = r.get(3)?;
            let label = if from_msg == to_msg {
              format!("m{to_msg}")
            } else {
              format!("m{from_msg}-{to_msg}")
            };
            Ok(Hit {
              label,
              snippet: format!("{topic}: {text}"),
            })
          })?
          .collect::<rusqlite::Result<Vec<_>>>()
        })
        .unwrap_or_default()
    };
    let hits = run(&compiled.strict);
    if !hits.is_empty() {
      return hits;
    }
    compiled.relaxed.as_deref().map_or_default(run)
  }

  /// Erase notes whose message provenance touches `[a, b]` (called on `purge`).
  /// Notes with explicit `refs` (e.g. `,0,2,`) are erased only if an id in `[a, b]`
  /// appears in `refs`; notes without explicit refs fall back to `[from_msg, to_msg]`.
  pub(super) fn purge_notes_span(&mut self, a: u64, b: u64) -> Result<usize> {
    let mut gone = 0usize;
    let rows: Vec<(i64, u64, u64, String)> = self
      .db
      .prepare("select id, from_msg, to_msg, refs from notes where from_msg <= ?1 and to_msg >= ?2")?
      .query_map(params![b, a], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
      .collect::<rusqlite::Result<_>>()?;
    for (id, _, _, refs) in rows {
      let touches = if refs.is_empty() {
        true
      } else {
        (a..=b).any(|m| refs.contains(&format!(",{m},")))
      };
      if touches {
        gone += self.db.execute("delete from notes where id = ?", [id])?;
      }
    }
    if gone > 0 && self.notes_cursor > a {
      self.notes_cursor = a;
    }
    Ok(gone)
  }

  /// Erase notes holding `text` (called on `purge_text`).
  pub fn sweep_notes(&mut self, text: &str) -> Result<usize> {
    let low = topic_key(text);
    let gone = self.db.execute(
      "delete from notes where instr(text, ?1) > 0 or instr(topic, ?2) > 0",
      params![text, low],
    )?;
    if gone > 0 {
      self.purged += 1;
      self.owe_wipe()?;
    }
    Ok(gone)
  }

  /// Advance `notes_cursor` past non-substantive spans when idle so we do not
  /// rescan imported or tool-only ranges forever.
  pub fn advance_notes_cursor_empty(&mut self, to: u64) {
    if to > self.notes_cursor {
      self.notes_cursor = to;
      let _ = self.save();
    }
  }
}

/// Extract the JSON array slice from a model reply that may include fences or prose.
fn extract_json_array(raw: &str) -> &str {
  let trimmed = raw.trim();
  if let (Some(start), Some(end)) = (trimmed.find('['), trimmed.rfind(']'))
    && start < end
  {
    return &trimmed[start..=end];
  }
  "[]"
}

/// Static system prompt for the background memory distiller (~200 tokens).
pub const DISTILL_PROMPT: &str = "You extract durable memory notes from a personal assistant's conversation.
Given <existing_notes> (optional) and <messages>, output ONLY a JSON array of notes worth remembering long-term across months:
[{\"topic\": \"short canonical topic\", \"text\": \"dense factual note\", \"msg\": 12}]

Rules:
- Keep ONLY durable facts, preferences, decisions, people, dates, schedules, project configs, identifiers, paths, ports, prices, constraints, and rules.
- Skip ephemeral chatter, greetings, status updates, fleeting moment-in-time remarks (e.g. \"stepping into a meeting now\"), and temporary tool steps. If nothing new or durable changed, output [].
- Copy exact literal values (names, numbers, dates, IDs, ports, paths, versions, prices) verbatim AND include plain category words so semantic queries find them (e.g. \"car vehicle maintenance APK inspection\").
- Reuse the exact topic string from <existing_notes> whenever a message updates, corrects, or adds to that topic (never put message numbers like [m28] inside topic); write the complete up-to-date note for that topic, and do not re-emit unchanged existing notes.
- Use {\"topic\": \"...\", \"delete\": true} only when the user explicitly retracts a previous note.
- Output valid JSON array only, no prose.";

#[cfg(test)]
mod tests {
  use super::*;
  use crate::memory::Msg;

  #[test]
  fn notes_upsert_search_and_purge_cleanly() {
    let dir = tempfile::tempdir().unwrap();
    let mut mem = Memory::load(dir.path()).unwrap();
    mem
      .push(vec![
        Msg::new(Kind::User, "Staging DB port is 5433 on staging-db.internal"),
        Msg::new(Kind::User, "Car APK inspection Dec 9 at Autobedrijf Smit, ~280 EUR"),
        Msg::new(Kind::User, "Actually staging DB moved to port 5434"),
      ])
      .unwrap();
    let raw = r#"```json
[
  {"topic": "staging database", "text": "Staging DB kestrel_staging on staging-db.internal port 5433", "msg": 0},
  {"topic": "car maintenance", "text": "Car vehicle APK inspection due Dec 9 at Autobedrijf Smit, budget ~280 EUR", "msg": 1}
]
```"#;
    assert_eq!(mem.apply_distill(0, 2, raw).unwrap(), 2);
    assert_eq!(mem.notes_cursor, 2);
    assert_eq!(mem.all_notes().len(), 2);

    // Updating the same topic — even if the model echoes `[mXX]` suffixes —
    // supersedes in place without creating duplicate rows.
    let update = r#"[{"topic": "Staging  Database [m0] [m2]", "text": "Staging DB on staging-db.internal moved to port 5434", "msg": 2}]"#;
    assert_eq!(mem.apply_distill(2, 3, update).unwrap(), 1);
    let notes = mem.all_notes();
    assert_eq!(notes.len(), 2);
    let db = notes.iter().find(|n| n.topic == "staging database").unwrap();
    assert!(db.text.contains("5434") && !db.text.contains("5433"));
    assert_eq!((db.from_msg, db.to_msg), (0, 2));
    assert_eq!(
      topic_key("clinic vaccine deliveries [m28] [#1..5]"),
      "clinic vaccine deliveries"
    );

    // Semantic/stemmed FTS search over notes.
    let hits = mem.search_notes("vehicle maintenance budget", 5);
    assert_eq!(hits.len(), 1);
    assert!(hits[0].snippet.contains("Autobedrijf Smit"));

    // Purge message 1 deletes the car note cleanly.
    mem.purge(None, 1).unwrap();
    assert!(mem.search_notes("Autobedrijf", 5).is_empty());
    assert_eq!(mem.all_notes().len(), 1);
  }
}
