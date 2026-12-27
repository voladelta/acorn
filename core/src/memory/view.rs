//! Views
//! =====
//! The chat's view fit lazily to its bytes by demanding and merging the most
//! due pairs only when approaching `high`, block-aligned compactor context,
//! and multi-level/windowed `unfold`.

use super::*;
use std::collections::BinaryHeap;

impl Memory {
  /// A node of the view or above it: its text, or WAIT if not built.
  pub fn text(&self, part: Part) -> &str {
    self.nodes.get(&part.slot()).map_or(WAIT, String::as_str)
  }

  /// A line's bytes as calls get it: none until built.
  pub(super) fn size(&self, part: Part) -> usize {
    if self.built(part) { self.text(part).len() } else { 0 }
  }

  /// Grow the view to `count`, lazily demand merges when `view.size` nears
  /// `high`, and commit a batch merge once `view.size` crosses `high`.
  pub fn fit(&mut self, next: bool) {
    let mut gone = Vec::new();
    let count = self.count;
    let mut view = std::mem::take(&mut self.view);
    let (parts_before, batch_before) = (view.parts.len(), view.batch);
    self.reach(&mut view, count);

    // Lazily demand only the parent merges needed when approaching `high`
    // (prefetch at 75% so parents are warm before `high` is hit).
    let prefetch = view.high * 3 / 4;
    if view.size > prefetch || view.batch {
      let needed = self.plan_needed_parents(&view);
      for parent in needed {
        self.demand(parent);
      }
    }

    if view.size > view.high || (next && view.batch) {
      let merged = self.merge(&view);
      let ready_to_commit = next
        || merged.size <= (view.high / 2).max(view.size.saturating_sub(view.high))
        || (merged.parts.len() < view.parts.len()
          && merged.size <= view.high
          && self.plan_needed_parents(&view).is_empty());
      if ready_to_commit {
        view.parts = merged.parts;
        view.size = merged.size;
        gone.extend(merged.gone);
        if view.size > prefetch {
          for parent in self.plan_needed_parents(&view) {
            self.demand(parent);
          }
        }
      }
      view.batch = view.size > view.high / 2 && !self.plan_needed_parents(&view).is_empty();
    }

    let changed = view.parts.len() != parts_before || view.batch != batch_before;
    self.view = view;
    for part in gone {
      if !self.held(part) {
        self.nodes.remove(&part.slot());
      }
    }
    if changed && let Err(err) = self.save() {
      eprintln!("memory: state: {err}");
    }
    self.fitted = true;
  }

  fn reach(&self, view: &mut View, end: u64) {
    for i in view.end()..end {
      view.parts.push(Part::leaf(i));
      view.size += self.size(Part::leaf(i));
    }
  }

  /// Compact recent tail of the view before `part.ctx()` for L0 leaf
  /// pronoun/reference resolution (capped at `SEEN` bytes). L1+ merges operate
  /// on two already-contextualized summary lines and need no `<chat>` prefix.
  pub fn compaction_blocks(&self, part: Part) -> Vec<crate::Block> {
    if part.l > 0 {
      return Vec::new();
    }
    let end = part.ctx().min(self.count);
    let (whole_parts, boundary) = prefix(&self.view.parts, end);
    let all: Vec<String> = whole_parts
      .iter()
      .filter(|p| self.built(**p))
      .map(|&p| format!("{}\n", line(p, self.text(p))))
      .chain(boundary.filter_map(|p| self.node(p).map(|text| format!("{}\n", line(p, &text)))))
      .collect();
    if all.is_empty() {
      return Vec::new();
    }
    let mut bytes = 0usize;
    let mut start = all.len();
    for k in (0..all.len()).rev() {
      if bytes + all[k].len() > SEEN && start < all.len() {
        break;
      }
      bytes += all[k].len();
      start = k;
    }
    if start > 0 {
      let aligned = start.div_ceil(COMPACT_ALIGN) * COMPACT_ALIGN;
      if aligned < all.len() {
        start = aligned;
      }
    }
    let slice = &all[start..];
    vec![crate::Block::new(format!("<chat>\n{}</chat>\n", slice.concat()), false)]
  }

  /// Whether the view holds `part` or a node under it, or will.
  fn held(&self, part: Part) -> bool {
    let k = self.view.cover(part.span().0);
    k == self.view.parts.len() || self.view.parts[k].l <= part.l
  }

  /// Identify the unbuilt parent merges needed to reduce `from` down to
  /// `from.high / 2`, considering aligned pairs whose children are both built.
  fn plan_needed_parents(&self, from: &View) -> Vec<Part> {
    let t = from.end() as f64;
    let low = from.high / 2;
    let mut heap = BinaryHeap::new();
    let len = from.parts.len();
    for k in 0..len.saturating_sub(1) {
      let a = from.parts[k];
      let b = from.parts[k + 1];
      if a.i.is_multiple_of(2) && b.l == a.l && b.i == a.i + 1 && self.built(a) && self.built(b) && !self.built(a.up())
      {
        let d = (t + 1.0) / a.n() as f64 - a.i as f64;
        heap.push(Due { d, k, a, b });
      }
    }
    let mut est_size = from.size;
    let mut needed = Vec::new();
    while est_size > low {
      let Some(Due { a, b, .. }) = heap.pop() else { break };
      let up = a.up();
      let est_up = node_aim(up.l).min(self.size(a) + self.size(b));
      est_size = est_size + est_up - self.size(a) - self.size(b);
      needed.push(up);
    }
    needed
  }

  /// A view's most due pairs merged down to half, as their built parents allow.
  fn merge(&self, from: &View) -> Merged {
    let t = from.end() as f64;
    let low = from.high / 2;
    let mut view: Vec<Option<Part>> = from.parts.iter().copied().map(Some).collect();
    let len = view.len();
    let mut next: Vec<usize> = (1..=len).collect();
    let mut prev: Vec<isize> = (0..len as isize).map(|k| k - 1).collect();
    let mut heap = BinaryHeap::new();
    let mut gone = Vec::new();
    let offer = |heap: &mut BinaryHeap<Due>, view: &[Option<Part>], next: &[usize], k: isize| {
      if k < 0 {
        return;
      }
      let k = k as usize;
      let (Some(a), Some(Some(b))) = (view[k], view.get(next[k]).copied()) else {
        return;
      };
      if a.i % 2 != 0 || b.l != a.l || b.i != a.i + 1 || !self.built(a.up()) {
        return;
      }
      let d = (t + 1.0) / a.n() as f64 - a.i as f64;
      heap.push(Due { d, k, a, b });
    };
    let mut size = from.size;
    for k in 0..len {
      offer(&mut heap, &view, &next, k as isize);
    }
    while size > low {
      let Some(Due { k, a, b, .. }) = heap.pop() else { break };
      let j = next[k];
      if view[k] != Some(a) || view.get(j).copied().flatten() != Some(b) {
        continue;
      }
      let up = a.up();
      size = size + self.size(up) - self.size(a) - self.size(b);
      view[k] = Some(up);
      view[j] = None;
      next[k] = next[j];
      if next[j] < len {
        prev[next[j]] = k as isize;
      }
      gone.extend([a, b]);
      offer(&mut heap, &view, &next, prev[k]);
      offer(&mut heap, &view, &next, k as isize);
    }
    Merged {
      parts: view.into_iter().flatten().collect(),
      size,
      gone,
    }
  }

  /// The view's lines built before message `end`, in blocks (the last cut
  /// short), one marked: the last whole one, else the opening one.
  pub fn blocks(&self, end: u64, parts: &[Part]) -> Vec<crate::Block> {
    let (whole_parts, boundary) = prefix(parts, end);
    let lines: Vec<String> = whole_parts
      .iter()
      .filter(|p| self.built(**p))
      .map(|&p| format!("{}\n", line(p, self.text(p))))
      .chain(boundary.filter_map(|p| self.node(p).map(|text| format!("{}\n", line(p, &text)))))
      .collect();
    let whole = lines.len() / BLOCK;
    let mut blocks = vec![crate::Block::new("<chat>\n", whole == 0)];
    for k in 0..whole {
      blocks.push(crate::Block::new(
        lines[k * BLOCK..(k + 1) * BLOCK].concat(),
        k == whole - 1,
      ));
    }
    blocks.push(crate::Block::new(lines[whole * BLOCK..].concat() + "</chat>\n", false));
    blocks
  }

  /// The view's last `n` lines, oldest first; a message not summarized
  /// yet as its kind and its text's first NODE bytes, so the latest show
  /// at once.
  pub fn view_lines(&self, n: usize) -> Vec<String> {
    let shown = |p: Part| {
      if self.built(p) {
        return line(p, self.text(p));
      }
      if p.l == 0
        && let Some(m) = self.message(p.i)
      {
        return line(p, cut(&format!("{}: {}", m.kind.as_str(), flat(&m.text))));
      }
      line(p, WAIT)
    };
    let parts = &self.view.parts;
    parts[parts.len().saturating_sub(n)..]
      .iter()
      .map(|&p| shown(p))
      .collect()
  }

  /// The chat's view before message `end`, as a call's blocks.
  pub fn view_blocks(&self, end: u64) -> Vec<crate::Block> {
    self.blocks(end, &self.view.parts)
  }

  /// The node of the n messages from id, if in the chat.
  pub fn part(&self, id: u64, n: u64) -> Option<Part> {
    Part::of(id, n).filter(|_| id.checked_add(n).is_some_and(|end| end <= self.count))
  }

  /// Simple unfold (depth = 1, around = 0).
  pub fn unfold(&mut self, id: u64, n: u64, at: usize) -> String {
    self.unfold_with(id, n, at, 1, 0)
  }

  /// Open a line `id+n`:
  /// - When `n == 1` and `around > 0`, returns messages `[id-around..=id+around]`
  ///   with timestamps (up to `clip::CAP` chars) so one call reads a full exchange.
  /// - When `n == 1` and `around == 0`, returns message `id` whole (paged from `at`).
  /// - When `n > 1`, expands `depth` levels down (clamped `1..=4`, at most 16 lines)
  ///   so drilling down a deep block takes 1-2 tool calls instead of O(log N).
  pub fn unfold_with(&mut self, id: u64, n: u64, at: usize, depth: u32, around: u64) -> String {
    let Some(part) = self.part(id, n) else {
      self.look("unfold", 0);
      let roots: Vec<String> = roots(self.count).into_iter().map(Part::name).collect();
      return format!(
        "No line {id}+{n}: n is a power of 2, id a multiple of n. The tree's roots: {}.",
        roots.join(", ")
      );
    };
    self.look("unfold", 1);
    match part.halves() {
      None if around > 0 => {
        let radius = around.min(10);
        let lo = id.saturating_sub(radius);
        let hi = (id + radius).min(self.count.saturating_sub(1));
        let mut out = String::new();
        for i in lo..=hi {
          let Some(m) = self.message(i) else { continue };
          let when = m.when();
          let stamp = when.get(..16).unwrap_or(&when);
          let head = if stamp.is_empty() {
            format!("{i}+0|")
          } else {
            format!("{i}+0|{stamp}|")
          };
          if !out.is_empty() {
            out.push('\n');
          }
          out.push_str(&head);
          out.push_str(&m.show());
        }
        clip::page(&out, at)
      }
      None => {
        let mut root = self.message(id).expect("a message of the chat");
        root.text = clip::page(&root.text, at);
        if at > 0 {
          root.images.clear();
        }
        format!("{id}+0|{}", root.show())
      }
      Some(_) => {
        let steps = depth.clamp(1, 4).min(part.l);
        let mut frontier = vec![part];
        for _ in 0..steps {
          let mut next = Vec::with_capacity(frontier.len() * 2);
          for p in frontier {
            match p.halves() {
              Some([a, b]) => next.extend([a, b]),
              None => next.push(p),
            }
          }
          frontier = next;
        }
        frontier
          .into_iter()
          .map(|h| {
            let text = self.node(h).unwrap_or_else(|| WAIT.into());
            line(h, &text)
          })
          .collect::<Vec<_>>()
          .join("\n")
      }
    }
  }

  pub fn date(&self, id: u64) -> String {
    self
      .message(id)
      .map_or_else(|| format!("No message {id}."), |root| root.when())
  }

  /// Where a page of the chat starts on initial attach: the sticky hot tail
  /// cursor if initialized, else the last turn the view holds whole.
  pub fn turn(&self) -> u64 {
    if self.hot_from < self.count {
      return self.hot_from;
    }
    let from = self.view.parts.iter().rposition(|p| p.l > 0).map_or(0, |k| k + 1);
    let whole = &self.view.parts[from..];
    let user = whole.iter().rev().find(|p| {
      self
        .message(p.i)
        .is_some_and(|m| matches!(m.kind, Kind::User | Kind::Work))
    });
    user.or_else(|| whole.first()).map_or(self.count, |p| p.i)
  }

  /// Level l's nodes built, in order.
  pub fn level(&self, l: u32) -> Vec<(Part, String)> {
    let n = 1u64 << l;
    (0..self.count / n)
      .filter_map(|i| self.node(Part::new(l, i)).map(|t| (Part::new(l, i), t)))
      .collect()
  }

  /// The tree's levels: as many as the count's bits.
  pub fn levels(&self) -> u32 {
    self.count.bit_width()
  }
}

struct Merged {
  parts: Vec<Part>,
  size: usize,
  gone: Vec<Part>,
}

/// A pair of a view's lines to merge: how due, where.
struct Due {
  d: f64,
  k: usize,
  a: Part,
  b: Part,
}

impl PartialEq for Due {
  fn eq(&self, o: &Due) -> bool {
    self.cmp(o).is_eq()
  }
}
impl Eq for Due {}
impl PartialOrd for Due {
  fn partial_cmp(&self, o: &Due) -> Option<std::cmp::Ordering> {
    Some(self.cmp(o))
  }
}
impl Ord for Due {
  /// The most due first, then the oldest.
  fn cmp(&self, o: &Due) -> std::cmp::Ordering {
    self.d.total_cmp(&o.d).then(o.k.cmp(&self.k))
  }
}
