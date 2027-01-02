//! Search
//! ======
//! Safe FTS5 query compilation (hyphenated identifiers, paths, IPs, exact
//! phrases, OR, prefixes), automatic BM25 relaxed-OR fallback, and filtered
//! search over messages, summaries, and subagent logs.

use super::{CHAT, HITS, Memory, flat, local_time};
use crate::Kind;
use rusqlite::params;

/// How search hits are ordered.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Sort {
  #[default]
  Relevance,
  Recent,
}

impl Sort {
  pub fn parse(s: &str) -> Self {
    match s.trim().to_ascii_lowercase().as_str() {
      "recent" | "newest" | "time" => Self::Recent,
      _ => Self::Relevance,
    }
  }
}

/// Optional message-kind filter for message search.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum KindFilter {
  #[default]
  All,
  /// Conversational messages only: user, unii, work, note (skips tool/echo dumps).
  Chat,
  Only(Kind),
}

impl KindFilter {
  pub fn parse(s: &str) -> Self {
    match s.trim().to_ascii_lowercase().as_str() {
      "" | "all" => Self::All,
      "chat" | "talk" => Self::Chat,
      "user" => Self::Only(Kind::User),
      "unii" | "acorn" | "assistant" => Self::Only(Kind::Acorn),
      "tool" => Self::Only(Kind::Tool),
      "echo" => Self::Only(Kind::Echo),
      "work" => Self::Only(Kind::Work),
      "note" => Self::Only(Kind::Note),
      _ => Self::All,
    }
  }
}

/// Filters for `Memory::search_with`.
#[derive(Clone, Debug, Default)]
pub struct SearchOpts<'a> {
  pub kind: KindFilter,
  pub since: Option<&'a str>,
  pub until: Option<&'a str>,
  pub sort: Sort,
  pub limit: usize,
}

/// Compiled FTS5 query pair: the strict query (preserving implicit AND /
/// explicit OR / phrases / prefixes) and an optional relaxed BM25 OR query
/// used as fallback when the strict query returns zero hits.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompiledQuery {
  pub strict: String,
  pub relaxed: Option<String>,
}

const STOPWORDS: &[&str] = &[
  "a", "an", "and", "are", "as", "at", "be", "by", "did", "do", "does", "for", "from", "had", "has", "have", "how",
  "i", "in", "is", "it", "me", "my", "of", "on", "or", "our", "should", "that", "the", "this", "to", "was", "we",
  "were", "what", "when", "where", "which", "who", "why", "will", "with", "you", "your",
];

/// Compile a raw user/model query into a safe FTS5 MATCH expression.
/// Never fails on hyphens (`kestrel-api`, `2026-047`, `-16`), paths
/// (`/healthz`), IPs (`10.0.0.23`), or unclosed quotes.
pub fn compile_fts(raw: &str) -> Option<CompiledQuery> {
  let raw = raw.trim();
  if raw.is_empty() {
    return None;
  }
  #[derive(Clone)]
  enum Tok {
    Or,
    Term { expr: String, plain: String },
  }
  let mut toks: Vec<Tok> = Vec::new();
  let mut chars = raw.chars().peekable();
  while let Some(&c) = chars.peek() {
    if c.is_whitespace() {
      chars.next();
      continue;
    }
    if c == '"' {
      chars.next();
      let mut phrase = String::new();
      for ch in chars.by_ref() {
        if ch == '"' {
          break;
        }
        phrase.push(ch);
      }
      let clean = phrase.trim();
      if !clean.is_empty() {
        let escaped = clean.replace('"', "\"\"");
        toks.push(Tok::Term {
          expr: format!("\"{escaped}\""),
          plain: clean.to_string(),
        });
      }
      continue;
    }
    let mut word = String::new();
    while let Some(&ch) = chars.peek() {
      if ch.is_whitespace() || ch == '"' {
        break;
      }
      word.push(ch);
      chars.next();
    }
    if word == "OR" {
      if matches!(toks.last(), Some(Tok::Term { .. })) {
        toks.push(Tok::Or);
      }
      continue;
    }
    if word == "AND" || word == "NOT" {
      continue;
    }
    if let Some(prefix) = word.strip_suffix('*')
      && !prefix.is_empty()
      && prefix.chars().all(|ch| ch.is_alphanumeric() || ch == '_')
    {
      toks.push(Tok::Term {
        expr: format!("{prefix}*"),
        plain: prefix.to_string(),
      });
      continue;
    }
    let trimmed = word.trim_matches(|ch: char| matches!(ch, ',' | ';' | '?' | '!' | '(' | ')' | '[' | ']'));
    if trimmed.is_empty() || !trimmed.chars().any(char::is_alphanumeric) {
      continue;
    }
    if trimmed.chars().all(|ch| ch.is_alphanumeric() || ch == '_') {
      toks.push(Tok::Term {
        expr: trimmed.to_string(),
        plain: trimmed.to_string(),
      });
    } else {
      // Identifiers with hyphens, dots, slashes, colons (kestrel-api, 2026-047, /healthz, 10.0.0.23, -16)
      // must be quoted so FTS5 treats them as phrase tokens rather than NOT or column operators.
      let escaped = trimmed.replace('"', "\"\"");
      toks.push(Tok::Term {
        expr: format!("\"{escaped}\""),
        plain: trimmed.to_string(),
      });
    }
  }
  while matches!(toks.last(), Some(Tok::Or)) {
    toks.pop();
  }
  if toks.is_empty() {
    return None;
  }
  let strict = toks
    .iter()
    .map(|t| match t {
      Tok::Or => "OR",
      Tok::Term { expr, .. } => expr.as_str(),
    })
    .collect::<Vec<_>>()
    .join(" ");
  let has_or = toks.iter().any(|t| matches!(t, Tok::Or));
  let terms: Vec<&str> = toks
    .iter()
    .filter_map(|t| match t {
      Tok::Term { expr, plain } => {
        let low = plain.to_ascii_lowercase();
        (!STOPWORDS.contains(&low.as_str())).then_some(expr.as_str())
      }
      Tok::Or => None,
    })
    .collect();
  let relaxed = if !has_or && terms.len() >= 2 {
    Some(terms.join(" OR "))
  } else {
    None
  };
  Some(CompiledQuery { strict, relaxed })
}

/// One search hit from messages, summaries, or agents.
#[derive(Clone, Debug)]
pub struct Hit {
  pub label: String,
  pub snippet: String,
}

impl Memory {
  /// Up to `n` messages of a log (`CHAT`, or an agent's) matching `query`,
  /// newest first, preserving the simple `id|kind: snippet` shape for direct
  /// callers. Uses safe FTS5 compilation with Porter stemming and automatic
  /// BM25 OR-fallback when strict AND finds nothing.
  pub fn search(&self, log: &str, query: &str, n: usize) -> String {
    let opts = SearchOpts {
      sort: Sort::Recent,
      limit: n.clamp(1, HITS),
      ..SearchOpts::default()
    };
    let (hits, relaxed) = self.search_log(log, query, &opts);
    self.look("search", hits.len());
    if query.trim().is_empty() {
      return "Give a query: a word or name the message holds.".into();
    }
    if hits.is_empty() {
      return format!("No message matches {query}.");
    }
    let body = hits
      .into_iter()
      .map(|h| format!("{}|{}", h.label, h.snippet))
      .collect::<Vec<_>>()
      .join("\n");
    if relaxed {
      format!("(closest partial matches)\n{body}")
    } else {
      body
    }
  }

  /// Structured search across one log (`CHAT` or an agent name) with filters.
  pub fn search_log(&self, log: &str, query: &str, opts: &SearchOpts<'_>) -> (Vec<Hit>, bool) {
    let Some(compiled) = compile_fts(query) else {
      return (Vec::new(), false);
    };
    let end = if log == CHAT { self.count } else { u64::MAX >> 1 };
    let limit = opts.limit.clamp(1, HITS);
    let run = |fts: &str, sort: Sort| -> Vec<Hit> {
      // Order by true event timestamp (`m.date`), breaking ties by insertion id (`s.i`),
      // so old imported archives appended later never outrank newer live messages.
      let order = match sort {
        Sort::Relevance => "bm25(search), m.date desc, s.i desc",
        Sort::Recent => "m.date desc, s.i desc",
      };
      // Exclude memory-retrieval tool calls (`search`, `unfold`, `date`) and their
      // `echo` replies from default search so past search snippets never pollute
      // future search results. Still searchable when explicitly filtering by
      // `KindFilter::Only(Kind::Tool | Kind::Echo)`.
      const NO_RETRIEVAL_ECHOES: &str = "
           and not (
             m.kind = 'tool'
             and (
               m.text like 'search %' or m.text like 'search(%'
               or m.text like 'unfold %' or m.text like 'unfold(%'
               or m.text like 'date %' or m.text like 'date(%'
             )
           )
           and not (
             m.kind = 'echo'
             and exists (
               select 1 from msgs p
               where p.log = m.log and p.i = m.i - 1 and p.kind = 'tool'
                 and (
                   p.text like 'search %' or p.text like 'search(%'
                   or p.text like 'unfold %' or p.text like 'unfold(%'
                   or p.text like 'date %' or p.text like 'date(%'
                 )
             )
           )";
      let kind_clause = match opts.kind {
        KindFilter::All => NO_RETRIEVAL_ECHOES,
        KindFilter::Chat => "and m.kind in ('user', 'unii', 'work', 'note')",
        KindFilter::Only(k) => match k {
          Kind::User => "and m.kind = 'user'",
          Kind::Acorn => "and m.kind = 'unii'",
          Kind::Tool => "and m.kind = 'tool'",
          Kind::Echo => "and m.kind = 'echo'",
          Kind::Work => "and m.kind = 'work'",
          Kind::Note => "and m.kind = 'note'",
          Kind::Mind => "and m.kind = 'mind'",
        },
      };
      let since = opts.since.unwrap_or("");
      let until = opts.until.unwrap_or("");
      let sql = format!(
        "select s.i, m.kind, m.date, m.imported, snippet(search, 2, '', '', '…', 24)
         from search s
         join msgs m on m.log = s.log and m.i = s.i
         where search match ?1 and s.log = ?2 and s.i < ?3
           {kind_clause}
           and (?4 = '' or m.date >= ?4)
           and (?5 = '' or substr(m.date, 1, length(?5)) <= ?5)
         order by {order}
         limit ?6"
      );
      self
        .db
        .prepare(&sql)
        .and_then(|mut q| {
          q.query_map(params![fts, log, end, since, until, limit], |r| {
            let id: u64 = r.get(0)?;
            let kind: String = r.get(1)?;
            let date: String = r.get(2)?;
            let imported: bool = r.get(3)?;
            let snip: String = r.get(4)?;
            let when = local_time(&date);
            let stamp = when.get(..16).unwrap_or(&when);
            let tag = if imported { " [imported]" } else { "" };
            let label = if stamp.is_empty() {
              format!("{id}{tag}")
            } else {
              format!("{id}|{stamp}{tag}")
            };
            Ok(Hit {
              label,
              snippet: format!("{kind}: {}", flat(&snip)),
            })
          })?
          .collect::<rusqlite::Result<Vec<_>>>()
        })
        .unwrap_or_default()
    };
    let strict_hits = run(&compiled.strict, opts.sort);
    if !strict_hits.is_empty() {
      return (strict_hits, false);
    }
    if let Some(relaxed) = &compiled.relaxed {
      let relaxed_hits = run(relaxed, Sort::Relevance);
      if !relaxed_hits.is_empty() {
        return (relaxed_hits, true);
      }
    }
    (Vec::new(), false)
  }

  /// Search across all subagent logs (`log != ''`).
  pub fn search_agents(&self, query: &str, limit: usize, agent: Option<&str>) -> Vec<Hit> {
    let Some(compiled) = compile_fts(query) else {
      return Vec::new();
    };
    let limit = limit.clamp(1, HITS);
    let run = |fts: &str| -> Vec<Hit> {
      let sql = "select s.log, s.i, m.kind, snippet(search, 2, '', '', '…', 20)
                 from search s
                 join msgs m on m.log = s.log and m.i = s.i
                 where search match ?1 and s.log <> '' and (?3 is null or s.log = ?3 collate nocase)
                 order by bm25(search), s.i desc
                 limit ?2";
      self
        .db
        .prepare_cached(sql)
        .and_then(|mut q| {
          q.query_map(params![fts, limit, agent], |r| {
            let log: String = r.get(0)?;
            let id: u64 = r.get(1)?;
            let kind: String = r.get(2)?;
            let snip: String = r.get(3)?;
            Ok(Hit {
              label: format!("{log}#{id}"),
              snippet: format!("{kind}: {}", flat(&snip)),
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

  /// Search across built summary tree nodes (`nodes_search`).
  pub fn search_summaries(&self, query: &str, limit: usize) -> Vec<Hit> {
    let Some(compiled) = compile_fts(query) else {
      return Vec::new();
    };
    let limit = limit.clamp(1, HITS);
    let run = |fts: &str| -> Vec<Hit> {
      let sql = "select slot, snippet(nodes_search, 1, '', '', '…', 24)
                 from nodes_search
                 where nodes_search match ?1
                 order by bm25(nodes_search)
                 limit ?2";
      self
        .db
        .prepare_cached(sql)
        .and_then(|mut q| {
          q.query_map(params![fts, limit], |r| {
            let slot: u64 = r.get(0)?;
            let snip: String = r.get(1)?;
            let part = super::Part::at(slot);
            Ok(Hit {
              label: part.name(),
              snippet: flat(&snip),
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
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::memory::Msg;

  #[test]
  fn compile_fts_handles_hyphens_paths_ips_and_relaxed_fallback() {
    let q = compile_fts("kestrel-api /healthz 10.0.0.23 -16").unwrap();
    assert_eq!(q.strict, "\"kestrel-api\" \"/healthz\" \"10.0.0.23\" \"-16\"");
    assert_eq!(
      q.relaxed.as_deref(),
      Some("\"kestrel-api\" OR \"/healthz\" OR \"10.0.0.23\" OR \"-16\"")
    );

    let phrase = compile_fts("\"Osteria Luca\" OR bakery*").unwrap();
    assert_eq!(phrase.strict, "\"Osteria Luca\" OR bakery*");
    assert_eq!(phrase.relaxed, None);

    let unclosed = compile_fts("\"unclosed phrase").unwrap();
    assert_eq!(unclosed.strict, "\"unclosed phrase\"");
  }

  #[test]
  fn search_finds_hyphenated_identifiers_stemmed_words_and_relaxed_matches() {
    let dir = tempfile::tempdir().unwrap();
    let mut mem = Memory::load(dir.path()).unwrap();
    mem
      .push(vec![
        Msg::new(Kind::User, "Deploy kestrel-api on fly, health check /healthz"),
        Msg::new(
          Kind::User,
          "Last invoice 2026-047 to Bramhall, audio normalized to -16 LUFS",
        ),
        Msg::new(Kind::User, "Staging postgres runs on staging-db.internal port 5433"),
        Msg::new(Kind::Tool, "luau {\"code\":\"read('foo')\"}"),
      ])
      .unwrap();

    // Hyphenated tokens never error or misparse '-' as NOT.
    assert!(mem.search(CHAT, "kestrel-api", 5).contains("0|"));
    assert!(mem.search(CHAT, "2026-047", 5).contains("1|"));
    assert!(mem.search(CHAT, "-16 LUFS", 5).contains("1|"));
    assert!(mem.search(CHAT, "/healthz", 5).contains("0|"));

    // Porter stemming: "deployed" matches "Deploy", "invoices" matches "invoice".
    assert!(mem.search(CHAT, "deployed", 5).contains("0|"));
    assert!(mem.search(CHAT, "invoices", 5).contains("1|"));

    // Relaxed OR fallback: "staging database port" has no message with "database",
    // yet finds message 2 ("Staging postgres ... port 5433").
    let relaxed = mem.search(CHAT, "staging database port", 5);
    assert!(relaxed.contains("2|") && relaxed.contains("5433"), "{relaxed}");

    // Kind filter skips tool chatter when KindFilter::Chat is requested.
    let opts = SearchOpts {
      kind: KindFilter::Chat,
      limit: 10,
      ..SearchOpts::default()
    };
    let (hits, _) = mem.search_log(CHAT, "luau", &opts);
    assert!(hits.is_empty());
  }

  #[test]
  fn recent_sort_uses_event_time_not_insertion_id_and_tags_imports() {
    let dir = tempfile::tempdir().unwrap();
    let mut mem = Memory::load(dir.path()).unwrap();
    // Live 2026 message at id 0
    mem
      .push(vec![Msg {
        date: Some("2026-06-15T10:00:00Z".into()),
        ..Msg::new(Kind::User, "Kestrel API region is ams")
      }])
      .unwrap();
    // Historical 2023 import appended AFTER id 0 (gets higher id 1)
    mem.begin_import().unwrap();
    mem
      .stage_import(vec![crate::import::Msg {
        kind: Kind::User,
        text: "Kestrel API region is iad".into(),
        date: "2023-05-10T09:00:00Z".into(),
        more: false,
      }])
      .unwrap();
    mem.finish_import(1).unwrap();

    let opts = SearchOpts {
      sort: Sort::Recent,
      limit: 10,
      ..SearchOpts::default()
    };
    let (hits, _) = mem.search_log(CHAT, "Kestrel region", &opts);
    assert_eq!(hits.len(), 2);
    // Live 2026 message MUST rank before older 2023 import despite lower message id.
    assert!(hits[0].label.starts_with("0|"), "expected id 0 first: {hits:?}");
    assert!(!hits[0].label.contains("[imported]"), "{hits:?}");
    assert!(hits[1].label.starts_with("1|"), "expected id 1 second: {hits:?}");
    assert!(hits[1].label.contains("[imported]"), "{hits:?}");
  }

  #[test]
  fn search_excludes_retrieval_tool_calls_and_their_echoes() {
    let dir = tempfile::tempdir().unwrap();
    let mut mem = Memory::load(dir.path()).unwrap();
    mem
      .push(vec![
        Msg::new(Kind::User, "The secret passphrase is emerald-falcon."),
        Msg::new(Kind::Tool, r#"search {"query":"emerald-falcon"}"#),
        Msg::new(
          Kind::Echo,
          "0|2026-06-15 10:00|user: The secret passphrase is emerald-falcon.",
        ),
        Msg::new(Kind::Tool, r#"unfold {"id":0,"n":1}"#),
        Msg::new(Kind::Echo, "0+0|user: The secret passphrase is emerald-falcon."),
        Msg::new(Kind::Tool, r#"luau {"code":"print('emerald-falcon')"}"#),
        Msg::new(Kind::Echo, "emerald-falcon"),
      ])
      .unwrap();

    let opts = SearchOpts {
      kind: KindFilter::All,
      sort: Sort::Recent,
      limit: 10,
      ..SearchOpts::default()
    };
    let (hits, _) = mem.search_log(CHAT, "emerald-falcon", &opts);
    let ids: Vec<&str> = hits.iter().map(|h| h.label.split('|').next().unwrap()).collect();
    // Should include original user message (0) and real work tool+echo (5, 6),
    // but NEVER the `search`/`unfold` calls (1, 3) or their echoes (2, 4).
    assert!(ids.contains(&"0"), "{ids:?}");
    assert!(ids.contains(&"5"), "{ids:?}");
    assert!(ids.contains(&"6"), "{ids:?}");
    assert!(!ids.contains(&"1"), "search tool leaked: {ids:?}");
    assert!(!ids.contains(&"2"), "search echo leaked: {ids:?}");
    assert!(!ids.contains(&"3"), "unfold tool leaked: {ids:?}");
    assert!(!ids.contains(&"4"), "unfold echo leaked: {ids:?}");

    // Explicit `KindFilter::Only(Kind::Echo)` still allows inspecting echoes when requested.
    let echo_only = SearchOpts {
      kind: KindFilter::Only(Kind::Echo),
      limit: 10,
      ..SearchOpts::default()
    };
    let (echo_hits, _) = mem.search_log(CHAT, "emerald-falcon", &echo_only);
    assert_eq!(echo_hits.len(), 3);
  }
}
