//! Context Planner
//! ===============
//! Pure, deterministic context planning over a `Memory` snapshot.
//!
//! Enforces two formal invariants on every request:
//! 1. **Coverage:** the historical prefix `0..from` is partitioned contiguously
//!    by `Segment::Summary` and explicit `Segment::Unavailable` ranges
//!    (`seg[0].from == 0`, `seg[k].end == seg[k+1].from`, `seg.last().end == from`).
//!    Unbuilt or purged spans are never silently omitted, and both the model
//!    prompt and UI `Eye` derive from the same plan.
//! 2. **Boundedness:** `mandatory + history + durable + recent <= budget.available()`
//!    whenever mandatory content itself fits. Under normal load the chronological
//!    `<chat>` prefix is untouched so provider KV-cache hit rates stay maximal;
//!    under tight budgets the planner degrades deterministically (collapsing
//!    already-built tree pairs, trimming oldest recent messages, trimming oldest
//!    notes/facts, and folding oldest history into an explicit `Unavailable` span).

use super::{BLOCK, HOT_HIGH, Memory, NOTES_BUDGET, PINS, Part, Root, WAIT, line, prefix};
use crate::{Block, Img};

/// Head of the verbatim recent tail block.
const LATEST_HEAD: &str = "The chat's latest messages, whole, not summarized yet:\n\n";
/// Head of the pinned messages block.
pub const PINNED_HEAD: &str = "Pinned messages, kept whole however old:\n\n";

/// One contiguous segment in the historical prefix `0..from`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Segment {
  Summary { part: Part, text: String },
  Unavailable { from: u64, end: u64 },
}

impl Segment {
  /// Half-open message interval `[from, end)`.
  pub fn span(&self) -> (u64, u64) {
    match self {
      Self::Summary { part, .. } => {
        let (a, b) = part.span();
        (a, b + 1)
      }
      Self::Unavailable { from, end } => (*from, *end),
    }
  }

  /// Rendered line inside `<chat>` (always ends with `\n`).
  pub fn render_line(&self) -> String {
    match self {
      Self::Summary { part, text } => format!("{}\n", line(*part, text)),
      Self::Unavailable { from, end } => {
        let n = end.saturating_sub(*from);
        if n <= 1 {
          format!("{from}+1|{WAIT}\n")
        } else {
          format!(
            "{from}+{n}|(messages {from}..={} not summarized yet: unfold or search)\n",
            end - 1
          )
        }
      }
    }
  }

  fn rendered_bytes(&self) -> usize {
    self.render_line().len()
  }
}

/// Unified byte budget for an entire model request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Budget {
  /// Total byte limit for input + reserved output + safety margin.
  pub limit_bytes: usize,
  /// Bytes reserved for model output generation.
  pub reserved_output_bytes: usize,
  /// Safety margin for JSON framing and tokenizer variance.
  pub safety_margin_bytes: usize,
}

impl Budget {
  /// Default request budget scaled cleanly from the configured `view` cap.
  pub fn for_view(view_high: usize) -> Self {
    Self {
      limit_bytes: view_high + HOT_HIGH + PINS + NOTES_BUDGET + 96_000,
      reserved_output_bytes: 32_000,
      safety_margin_bytes: 16_000,
    }
  }

  /// Input bytes available after reserving output capacity and safety margin.
  pub fn available(&self) -> usize {
    self
      .limit_bytes
      .saturating_sub(self.reserved_output_bytes + self.safety_margin_bytes)
  }
}

/// Byte accounting returned with every `ContextPlan`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BudgetReport {
  pub mandatory_bytes: usize,
  pub history_bytes: usize,
  pub durable_bytes: usize,
  pub recent_bytes: usize,
  pub total_bytes: usize,
  pub available_bytes: usize,
  pub trimmed: bool,
}

/// Inputs to `Memory::plan`.
pub struct PlanInput<'a> {
  /// Boundary between compressed history (`0..from`) and verbatim tail (`from..count`).
  pub from: u64,
  /// Message intervals `[id, end)` excluded from `latest` (e.g., the new turn's messages).
  pub exclude: &'a [(u64, u64)],
  /// Bytes already committed to mandatory request sections (system prompt, tool specs,
  /// volatile tail, and the current turn's prompt).
  pub mandatory_bytes: usize,
  /// Pre-rendered explicit facts text (empty if none).
  pub facts: &'a str,
  /// Unified request budget.
  pub budget: Budget,
}

/// Deterministic context plan shared by both the model prompt and UI `Eye`.
#[derive(Clone, Debug)]
pub struct ContextPlan {
  pub from: u64,
  pub history: Vec<Segment>,
  pub facts: String,
  pub notes: String,
  pub pinned: String,
  pub recent: Vec<Root>,
  pub report: BudgetReport,
}

/// Format a whole message verbatim as `id+0|kind: text\n`.
fn whole_line(root: &Root) -> String {
  format!("{}+0|{}\n", root.i, root.show())
}

/// Format pinned messages as a single prompt section (empty if no pins).
pub fn format_pinned(mem: &Memory, from: u64) -> String {
  let lines: String = mem
    .pinned()
    .iter()
    .map(|root| {
      if root.i < from {
        whole_line(root)
      } else {
        format!("{}+0|(whole among the latest messages)\n", root.i)
      }
    })
    .collect();
  if lines.is_empty() {
    String::new()
  } else {
    format!("{PINNED_HEAD}{lines}\n")
  }
}

/// Format `recent` verbatim messages and collect their attached images.
pub fn format_recent(mem: &Memory, recent: &[Root]) -> crate::Say {
  let mut say = crate::Say::default();
  for root in recent {
    if say.text.is_empty() {
      say.text.push_str(LATEST_HEAD);
    }
    say.text.push_str(&whole_line(root));
    say.imgs.extend(mem.images(root.i));
  }
  say
}

/// Coalesce adjacent `Unavailable` segments so coverage remains compact and exact.
fn push_segment(out: &mut Vec<Segment>, seg: Segment) {
  if let (Some(Segment::Unavailable { end: prev_end, .. }), Segment::Unavailable { from, end }) = (out.last_mut(), &seg)
    && *prev_end == *from
  {
    *prev_end = *end;
    return;
  }
  out.push(seg);
}

/// Trim oldest body lines from a multi-line section (`Facts` or `Memory Notebook`)
/// until it fits within `max_bytes` (or returns empty if even the header does not fit).
fn trim_section_oldest(section: &str, max_bytes: usize) -> String {
  if section.len() <= max_bytes {
    return section.to_string();
  }
  if max_bytes == 0 {
    return String::new();
  }
  let Some((head, body)) = section.split_once("\n\n") else {
    return String::new();
  };
  let prefix = format!("{head}\n\n");
  if prefix.len() >= max_bytes {
    return String::new();
  }
  let room = max_bytes - prefix.len();
  let lines: Vec<&str> = body.lines().collect();
  let mut kept = Vec::new();
  let mut used = 0usize;
  for &l in lines.iter().rev() {
    let need = l.len() + 1;
    if used + need > room {
      break;
    }
    used += need;
    kept.push(l);
  }
  if kept.is_empty() {
    return String::new();
  }
  kept.reverse();
  format!("{prefix}{}\n", kept.join("\n"))
}

impl Memory {
  /// Build an exact, contiguous partition of `0..end` from `self.view.parts`.
  /// Every message in `0..end` is represented either by a built `Segment::Summary`
  /// or an explicit `Segment::Unavailable` range — never silently dropped.
  pub fn partition(&self, end: u64) -> Vec<Segment> {
    let end = end.min(self.count);
    if end == 0 {
      return Vec::new();
    }
    let (whole_parts, boundary) = prefix(&self.view.parts, end);
    let mut out = Vec::new();
    let mut cursor = 0u64;
    for part in whole_parts.iter().copied().chain(boundary) {
      let (a, b) = part.span();
      if a > cursor {
        push_segment(&mut out, Segment::Unavailable { from: cursor, end: a });
      }
      if self.built(part) {
        push_segment(
          &mut out,
          Segment::Summary {
            part,
            text: self.text(part).to_string(),
          },
        );
      } else if let Some(text) = self.node(part) {
        push_segment(&mut out, Segment::Summary { part, text });
      } else {
        push_segment(&mut out, Segment::Unavailable { from: a, end: b + 1 });
      }
      cursor = b + 1;
    }
    if cursor < end {
      push_segment(&mut out, Segment::Unavailable { from: cursor, end });
    }
    out
  }

  /// Compute a pure, deterministic `ContextPlan` over the current snapshot.
  pub fn plan(&self, input: &PlanInput<'_>) -> ContextPlan {
    let from = input.from.min(self.count);
    let mut history = self.partition(from);
    let mut facts = input.facts.to_string();
    let mut notes = self.notes_prompt().map_or_else(String::new, |b| b.text);
    let pinned = format_pinned(self, from);
    let mut recent: Vec<Root> = (from..self.count)
      .filter(|id| !input.exclude.iter().any(|&(a, b)| (a..b).contains(id)))
      .filter_map(|id| self.message(id))
      .collect();

    let available = input.budget.available();
    let hist_bytes = |h: &[Segment]| -> usize {
      if h.is_empty() {
        0
      } else {
        "<chat>\n</chat>\n".len() + h.iter().map(Segment::rendered_bytes).sum::<usize>()
      }
    };
    let rec_bytes = |r: &[Root]| -> usize {
      if r.is_empty() {
        0
      } else {
        LATEST_HEAD.len() + r.iter().map(|m| whole_line(m).len()).sum::<usize>()
      }
    };

    let mut trimmed = false;

    // Step 1: If over budget, collapse oldest aligned summary pairs in `history`
    // using already-built higher tree nodes (preserves exact 0..from coverage).
    let total = |h: &[Segment], f: &str, n: &str, p: &str, r: &[Root]| {
      input.mandatory_bytes + hist_bytes(h) + f.len() + n.len() + p.len() + rec_bytes(r)
    };
    if total(&history, &facts, &notes, &pinned, &recent) > available {
      trimmed = true;
      let mut collapsed = true;
      while collapsed && total(&history, &facts, &notes, &pinned, &recent) > available {
        collapsed = false;
        let mut next = Vec::with_capacity(history.len());
        let mut k = 0;
        while k < history.len() {
          if !collapsed
            && k + 1 < history.len()
            && let (Segment::Summary { part: a, .. }, Segment::Summary { part: b, .. }) = (&history[k], &history[k + 1])
            && a.i.is_multiple_of(2)
            && b.l == a.l
            && b.i == a.i + 1
            && let Some(parent_text) = self.node(a.up())
          {
            next.push(Segment::Summary {
              part: a.up(),
              text: parent_text,
            });
            k += 2;
            collapsed = true;
            continue;
          }
          next.push(history[k].clone());
          k += 1;
        }
        history = next;
      }
    }

    // Step 2: Trim oldest `recent` messages if still over budget (keeping at
    // least the single most recent message when possible).
    while recent.len() > 1 && total(&history, &facts, &notes, &pinned, &recent) > available {
      trimmed = true;
      recent.remove(0);
    }

    // Step 3: Trim oldest Memory Notebook lines, then oldest Facts lines.
    if total(&history, &facts, &notes, &pinned, &recent) > available && !notes.is_empty() {
      trimmed = true;
      let over = total(&history, &facts, &notes, &pinned, &recent) - available;
      notes = trim_section_oldest(&notes, notes.len().saturating_sub(over));
    }
    if total(&history, &facts, &notes, &pinned, &recent) > available && !facts.is_empty() {
      trimmed = true;
      let over = total(&history, &facts, &notes, &pinned, &recent) - available;
      facts = trim_section_oldest(&facts, facts.len().saturating_sub(over));
    }

    // Step 4: Fold the two oldest `history` segments into a single explicit leading
    // `Segment::Unavailable` marker while preserving exact 0..from coverage.
    // Strictly terminates because each iteration reduces `history.len()` by 1.
    while history.len() > 1 && total(&history, &facts, &notes, &pinned, &recent) > available {
      trimmed = true;
      let first = history.remove(0);
      let second = history.remove(0);
      history.insert(
        0,
        Segment::Unavailable {
          from: first.span().0,
          end: second.span().1,
        },
      );
    }

    // Step 5: Last resort — drop the last recent message if mandatory + pinned + 1 segment still exceed budget.
    if !recent.is_empty() && total(&history, &facts, &notes, &pinned, &recent) > available {
      trimmed = true;
      recent.clear();
    }

    let history_bytes = hist_bytes(&history);
    let durable_bytes = facts.len() + notes.len() + pinned.len();
    let recent_bytes = rec_bytes(&recent);
    let total_bytes = input.mandatory_bytes + history_bytes + durable_bytes + recent_bytes;

    ContextPlan {
      from,
      history,
      facts,
      notes,
      pinned,
      recent,
      report: BudgetReport {
        mandatory_bytes: input.mandatory_bytes,
        history_bytes,
        durable_bytes,
        recent_bytes,
        total_bytes,
        available_bytes: available,
        trimmed,
      },
    }
  }
}

/// Format a slice of history `Segment`s into `<chat>` blocks in `BLOCK`-line
/// cacheable chunks (marking the last whole chunk for provider KV-cache reuse).
pub fn render_history(segments: &[Segment]) -> Vec<Block> {
  let lines: Vec<String> = segments.iter().map(Segment::render_line).collect();
  let whole = lines.len() / BLOCK;
  let mut blocks = vec![Block::new("<chat>\n", whole == 0)];
  for k in 0..whole {
    blocks.push(Block::new(lines[k * BLOCK..(k + 1) * BLOCK].concat(), k == whole - 1));
  }
  blocks.push(Block::new(lines[whole * BLOCK..].concat() + "</chat>\n", false));
  blocks
}

impl ContextPlan {
  /// Render the `<chat>` historical blocks in `BLOCK`-line cacheable chunks.
  pub fn history_blocks(&self) -> Vec<Block> {
    render_history(&self.history)
  }

  /// UI `Eye` segments derived directly from the exact same `history` partition
  /// sent to the model (`(start_id, length)`).
  pub fn eye_segments(&self) -> Vec<(u64, u64)> {
    self
      .history
      .iter()
      .map(|seg| {
        let (a, b) = seg.span();
        (a, b - a)
      })
      .collect()
  }

  /// Render the full cache-optimal block stack:
  /// 1. `<chat>` historical partition (`0..from`)
  /// 2. Durable memory (`Facts` -> `Memory Notebook` -> `Pinned`)
  /// 3. Verbatim recent tail (`latest`) + attached images
  pub fn render_blocks(&self, mem: &Memory) -> (Vec<Block>, Vec<Img>) {
    let mut blocks = self.history_blocks();
    if !self.facts.is_empty() {
      blocks.push(Block::new(self.facts.clone(), false));
    }
    if !self.notes.is_empty() {
      blocks.push(Block::new(self.notes.clone(), false));
    }
    if !self.pinned.is_empty() {
      blocks.push(Block::new(self.pinned.clone(), false));
    }
    let say = format_recent(mem, &self.recent);
    if !say.text.is_empty() {
      blocks.push(Block::new(say.text, true));
    }
    (blocks, say.imgs)
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::Kind;
  use crate::memory::Msg;

  fn assert_exact_partition(segs: &[Segment], end: u64) {
    if end == 0 {
      assert!(segs.is_empty());
      return;
    }
    assert_eq!(segs.first().unwrap().span().0, 0);
    for pair in segs.windows(2) {
      assert_eq!(pair[0].span().1, pair[1].span().0, "gap or overlap: {segs:?}");
    }
    assert_eq!(segs.last().unwrap().span().1, end);
  }

  #[test]
  fn partition_never_drops_unbuilt_ranges_and_coalesces_unavailable_gaps() {
    let dir = tempfile::tempdir().unwrap();
    let mut mem = Memory::load(dir.path()).unwrap();
    mem
      .push((0..6).map(|k| Msg::new(Kind::User, format!("msg {k}"))).collect())
      .unwrap();
    // Build only leaves 0, 1 and 5; leave 2, 3, 4 unbuilt.
    mem
      .store(&[
        (Part::leaf(0), "user: msg 0".into()),
        (Part::leaf(1), "user: msg 1".into()),
        (Part::leaf(5), "user: msg 5".into()),
      ])
      .unwrap();
    mem.fit(false);

    for end in 0..=mem.count {
      let segs = mem.partition(end);
      assert_exact_partition(&segs, end);
    }
    let full = mem.partition(6);
    assert!(
      full.contains(&Segment::Unavailable { from: 2, end: 5 }),
      "adjacent unbuilt leaves 2..5 coalesce into one explicit Unavailable range: {full:?}"
    );
    let rendered: String = full.iter().map(Segment::render_line).collect();
    assert!(
      rendered.contains("2+3|(messages 2..=4 not summarized yet"),
      "{rendered}"
    );
  }

  #[test]
  fn plan_enforces_strict_budget_and_preserves_coverage_invariant() {
    let dir = tempfile::tempdir().unwrap();
    let mut mem = Memory::load(dir.path()).unwrap();
    mem
      .push(
        (0..12)
          .map(|k| Msg::new(Kind::User, format!("message {k} {}", "w".repeat(250))))
          .collect(),
      )
      .unwrap();
    for i in 0..12 {
      mem
        .store(&[(Part::leaf(i), format!("summary {i} {}", "s".repeat(160)))])
        .unwrap();
    }
    // Also build L1 parents for 0..8 so planner can collapse pairs before folding.
    for i in 0..4 {
      mem
        .store(&[(Part::new(1, i), format!("merged pair {i} {}", "m".repeat(100)))])
        .unwrap();
    }
    mem.fit(false);

    let budget = Budget {
      limit_bytes: 2_000,
      reserved_output_bytes: 400,
      safety_margin_bytes: 100,
    };
    let plan = mem.plan(&PlanInput {
      from: 10,
      exclude: &[],
      mandatory_bytes: 300,
      facts: "# Facts\n\n#1 user / editor: Zed\n#2 user / lang: Rust\n",
      budget,
    });
    assert_exact_partition(&plan.history, 10);
    assert!(plan.report.trimmed);
    assert!(
      plan.report.total_bytes <= plan.report.available_bytes,
      "plan must enforce budget: {:?}",
      plan.report
    );
    // Eye segments must cover the exact same 0..10 partition as the model's history.
    let covered: u64 = plan.eye_segments().iter().map(|(_, n)| *n).sum();
    assert_eq!(covered, 10);
  }
}
