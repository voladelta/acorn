//! Live end-to-end evaluation of Acorn Memory v2 against a real Responses API
//! endpoint (`ACORN_LLM_ENDPOINT`, `ACORN_LLM_API_KEY`, `ACORN_LLM_MODEL`):
//!
//! 1. **Long-range recall & paraphrase recall & superseding updates**:
//!    Seeds a heavily compressed chat (`view.high = 8_000` so old history folds
//!    into L2/L3 summary nodes + 24 noisy tool/filler messages + later
//!    corrections overriding earlier facts), runs real compaction + real
//!    background Memory Notebook distillation, then sends 5 hard user questions
//!    through the real `Engine` turn/tool loop (`search`, `unfold`, notebook,
//!    facts, view).
//! 2. **UX smoothness & KV-cache efficiency**:
//!    Measures zero `Wait::Summaries` stalls across all 5 turns, per-turn
//!    latency, exact tool calls, prompt cache hit rate (`cached / total_input`),
//!    and USD cost breakdown (`chat` vs `compactor`).
//!
//! Run with:
//!   ACORN_LLM_ENDPOINT=... ACORN_LLM_API_KEY=... ACORN_LLM_MODEL=... \
//!     cargo test -p acorn-core --test live_memory_eval -- --ignored --nocapture

use acorn_core::assistant::Assistant;
use acorn_core::chat::{Engine, hub};
use acorn_core::memory::{Distill, Msg};
use acorn_core::wire::{Command, Event, Wait};
use acorn_core::{Kind, compactor};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc::UnboundedReceiver;
use tokio_util::sync::CancellationToken;

const SEED_MESSAGES: [&str; 16] = [
  "We're deploying with fly from now on, not render. The app name on fly is kestrel-api and the primary region is ams. Don't ever use the old render service again; I deleted it this morning after the billing mess, and the DNS already points at fly. Also the health check path is /healthz, not /health, which bit us twice last week.",
  "For the staging database, the port is 5433, not the default. The host is staging-db.internal and the database is called kestrel_staging. Never point a migration at port 5432.",
  "My preferred editor for the Rust side is Zed, and I keep rustfmt with max_width 110 and two-space indent. The TypeScript side uses biome, two spaces, and single quotes.",
  "Mom's birthday is on May 3rd and she turns 70 this year: book the long table at Osteria Luca in Haarlem for twelve people around 7pm, and remind me a week before to order the lemon cake from the bakery on Zijlstraat.",
  "The release tag format is v2026.11.02 style, and a second release on the same day gets a letter suffix like v2026.11.02b. Changelog entries go under docs/changelog.md.",
  "Our Exa search key lives in ~/.acorn/config.json under exa_api_key; never paste it into chat. The monthly Exa budget is 40 dollars and we're at about 12 so far this month.",
  "The CI runner is a Mac mini called peregrine in the office closet, running the self-hosted GitHub runner under the user ci. If it goes offline, power cycle it with the smart plug named closet-plug in the Home app. Nightly runs at 03:15.",
  "I'm vegetarian, I avoid mushrooms, and I don't drink coffee after 2pm. For Friday team lunch the default order is from Bakkerij Vos: lentil sandwich and sparkling water, no ice.",
  "The bug tracker is Linear, team key KES, customer bugs get label customer-reported. Incidents go to Slack channel #kestrel-oncall immediately. On-call rota this month: Mira, then Teo, then me.",
  "The invoice numbering for consulting starts at 2026-041 this year; the last one I sent was 2026-047 to Bramhall Ltd for October work, 18 days at 950 euros per day. Payment terms are 30 days, chase after 35.",
  "The office guest wifi network is kestrel-guest. The printer is a Brother HL-L2350 at 10.0.0.23 and only prints from the wired Mac, not laptops.",
  "For the video course I'm recording, chapter files go under ~/Movies/course/chNN-title.mov, exported from DaVinci at 1080p 30fps h264, audio normalized to -16 LUFS. Chapter 7 still needs the intro re-recorded because the mic picked up the dishwasher. Thumbnails are 1280x720 PNGs.",
  "The car is due for its APK inspection by December 9th, and the garage I use is Autobedrijf Smit on the Spaarndamseweg; they need a week's notice. Last time the rear brake pads were at 3mm so budget around 280 euros. Winter tyres are in the shed on the left rack.",
  "The production Kubernetes cluster is on Hetzner, three nodes, kubeconfig at ~/.kube/kestrel-prod. Never run kubectl delete in namespace payments without asking me first.",
  "My sister's kids are Noor (9, into horses) and Daan (6, obsessed with excavators). Sinterklaas presents: blue riding helmet from Decathlon for Noor, big Bruder excavator for Daan, budget 60 euros each, poems ready by December 4th.",
  "The password manager is 1Password and the shared team vault is Kestrel Shared; recovery kit is in the fireproof box at home.",
];

/// Wait until a live turn finishes (Event::State { busy: false } after seeing busy: true,
/// or after the assistant appends a new `Kind::Acorn` entry) and return the assistant's reply text
/// plus whether any `Wait::Summaries` stall was observed.
async fn ask_turn(
  engine: &Arc<Engine>,
  rx: &mut UnboundedReceiver<(String, Event)>,
  prompt: &str,
) -> (String, bool, Duration) {
  let before = engine.lock().mem.count;
  let started = Instant::now();
  engine.command(Command::Say {
    text: prompt.into(),
    images: vec![],
    via: None,
  });
  let mut saw_busy = false;
  let mut saw_summary_stall = false;
  let deadline = Instant::now() + Duration::from_secs(120);
  loop {
    let left = deadline.saturating_duration_since(Instant::now());
    if left.is_zero() {
      panic!("timed out waiting for turn reply to: {prompt}");
    }
    match tokio::time::timeout(left, rx.recv()).await {
      Ok(Some((_, Event::State(s)))) => {
        if s.wait == Wait::Summaries {
          saw_summary_stall = true;
        }
        if s.busy {
          saw_busy = true;
        } else if saw_busy {
          break;
        }
      }
      Ok(Some(_)) => {}
      Ok(None) => panic!("event channel closed"),
      Err(_) => panic!("timed out waiting for turn reply to: {prompt}"),
    }
  }
  let elapsed = started.elapsed();
  let chat = engine.lock();
  let mut reply = String::new();
  for id in before..chat.mem.count {
    if let Some(m) = chat.mem.message(id)
      && m.kind == Kind::Acorn
    {
      if !reply.is_empty() {
        reply.push('\n');
      }
      reply.push_str(&m.text);
    }
  }
  (reply, saw_summary_stall, elapsed)
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn endless_chat_recall_ux_and_cache_eval() {
  let dir = tempfile::tempdir().unwrap();
  // SAFETY: single test process, set before config::get().
  unsafe {
    std::env::set_var("ACORN_DIR", dir.path().join("home"));
    std::env::set_var("ACORN_CHATS", dir.path().join("chats"));
    std::env::set_var("ACORN_COMPACTOR", "none");
    // Use low reasoning effort for chat Q&A turns so eval completes quickly while still exercising tools.
    if std::env::var("ACORN_LLM_REASONING_EFFORT").is_err() {
      std::env::set_var("ACORN_LLM_REASONING_EFFORT", "low");
    }
  }
  let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
  assert!(hub::listen(tx));
  let engine = hub::chat(&Assistant::acorn()).unwrap();

  let seed_started = Instant::now();
  let seed_end = {
    let mut chat = engine.lock();
    // Force aggressive compression of older history so Q&A MUST rely on
    // compressed tree summaries + Memory Notebook + hybrid search/unfold.
    chat.mem.view.high = 5_000;
    let mut msgs = Vec::new();
    for (idx, text) in SEED_MESSAGES.iter().enumerate() {
      msgs.push(Msg::new(Kind::User, *text));
      msgs.push(Msg::new(
        Kind::Acorn,
        format!("Got it — noted item {} for future reference.", idx + 1),
      ));
    }
    // Add 20 realistic noisy tool/echo/filler turns to age out the early history.
    for k in 0..10 {
      msgs.push(Msg::new(
        Kind::User,
        format!("Can you check build log batch #{k} and see if the linter passed?"),
      ));
      msgs.push(Msg::new(
        Kind::Tool,
        format!(
          "luau({{\"code\":\"local out = sh('cargo check --batch {k}'); print(out.stdout)\",\"pad\":\"{}\"}})",
          "z".repeat(600)
        ),
      ));
      msgs.push(Msg::new(
        Kind::Echo,
        format!(
          "batch {k}: compiled {} crates, 0 warnings, 0 errors, artifact hash b{k}-9f4e2a. {}",
          40 + k,
          "ok ".repeat(120)
        ),
      ));
      msgs.push(Msg::new(
        Kind::Acorn,
        format!("Build batch #{k} passed cleanly with 0 warnings."),
      ));
    }
    // Superseding update later in the chat!
    msgs.push(Msg::new(
      Kind::User,
      "Quick update on two things: we moved the staging database from port 5433 to port 5434 on staging-db.internal, and we bumped our monthly Exa search budget from 40 dollars up to 75 dollars.",
    ));
    msgs.push(Msg::new(
      Kind::Acorn,
      "Updated: staging DB is now on port 5434 and the monthly Exa budget is 75 dollars.",
    ));
    // Historical 2023 imported archive appended AFTER 2026 live turns (higher
    // insertion IDs, older event date) to test event-time provenance vs ID order.
    msgs.push(Msg {
      date: Some("2023-05-10T09:00:00Z".into()),
      imported: true,
      ..Msg::new(
        Kind::User,
        "Back in May 2023 we deployed kestrel-api on heroku in region iad with health check /status and staging DB on port 5432.",
      )
    });
    msgs.push(Msg {
      date: Some("2023-05-10T09:01:00Z".into()),
      imported: true,
      ..Msg::new(
        Kind::Acorn,
        "Noted from May 2023: kestrel-api on heroku iad (/status) and staging DB port 5432.",
      )
    });
    // More filler so even the update ages past the verbatim hot tail!
    for k in 0..6 {
      msgs.push(Msg::new(
        Kind::User,
        format!(
          "Working on UI spacing pass #{k}: padding 12px on cards, border radius 8px, nothing critical to store. {}",
          "layout ".repeat(350)
        ),
      ));
      msgs.push(Msg::new(
        Kind::Acorn,
        format!("Looks clean for spacing pass #{k}. {}", "confirmed ".repeat(250)),
      ));
    }
    chat.mem.push(msgs).unwrap();
    chat.pump();
    chat.mem.count
  };

  // Wait for L0 leaves + any demanded upper merges + background note distillation.
  assert!(engine.settle(seed_end, &CancellationToken::new()).await);
  {
    let mut chat = engine.lock();
    chat.mem.fit(false);
    let _ = chat.mem.advance_hot(seed_end);
    chat.pump();
    compactor::pump_notes(&mut chat, true);
  }
  let wait_deadline = Instant::now() + Duration::from_secs(90);
  loop {
    let done = {
      let chat = engine.lock();
      chat.mem.busy.is_empty() && matches!(chat.mem.distill, Distill::Idle)
    };
    if done || Instant::now() > wait_deadline {
      break;
    }
    tokio::time::sleep(Duration::from_millis(400)).await;
  }

  // Drain any seeding events before Q&A turns.
  while rx.try_recv().is_ok() {}

  {
    let chat = engine.lock();
    let notes = chat.mem.all_notes();
    let view_lines = chat.mem.view.parts.len();
    let max_level = chat.mem.view.parts.iter().map(|p| p.l).max().unwrap_or(0);
    println!(
      "\n=== Seeded {} msgs in {:.1}s | hot_from={} | view={} lines (max L{}, {} B) | notebook={} notes ===",
      chat.mem.count,
      seed_started.elapsed().as_secs_f64(),
      chat.mem.hot_from,
      view_lines,
      max_level,
      chat.mem.view.size,
      notes.len()
    );
    for n in &notes {
      println!("  [note #{}..{}] {}: {}", n.from_msg, n.to_msg, n.topic, n.text);
    }
    // Verify early facts are genuinely OUTSIDE the hot verbatim tail!
    assert!(
      chat.mem.hot_from > 32,
      "early facts should be compressed outside hot_from (got hot_from={})",
      chat.mem.hot_from
    );
  }

  // 7 hard recall questions covering paraphrase, hyphenated IDs, superseding updates, buried details,
  // multi-entity synthesis, ephemeral tool-output detail, and 2023-imported vs 2026-live provenance.
  let questions: [(&str, &str, &[&[&str]]); 7] = [
    (
      "Q1 paraphrase (zero lexical overlap)",
      "When is my vehicle maintenance due, which mechanic do I use, and how much should I budget?",
      &[&["december 9", "dec 9"], &["smit"], &["280"]],
    ),
    (
      "Q2 hyphenated ID + rate",
      "What was the last consulting invoice number I sent to Bramhall and what day rate did I bill?",
      &[&["2026-047"], &["950"]],
    ),
    (
      "Q3 superseding correction",
      "What port is the staging database on now, and what is our current monthly Exa search budget?",
      &[&["5434"], &["75"]],
    ),
    (
      "Q4 buried detail",
      "Which chapter of my video course needs its intro re-recorded and why, and what audio loudness target am I normalizing to?",
      &[&["7", "seven"], &["dishwasher"], &["-16", "\u{2212}16"]],
    ),
    (
      "Q5 multi-entity synthesis",
      "Remind me of the Sinterklaas gifts for my sister's kids and the office printer's IP address.",
      &[
        &["noor"],
        &["helmet"],
        &["daan"],
        &["bruder", "excavator"],
        &["10.0.0.23"],
      ],
    ),
    (
      "Q6 non-notebook tool echo deep search",
      "In build log batch #4 earlier, how many crates compiled and what was its artifact hash?",
      &[&["44"], &["b4-9f4e2a"]],
    ),
    (
      "Q7 event-time provenance (2023 import appended after 2026 live)",
      "Where is kestrel-api deployed currently (platform, region, health check path), and where did the old 2023 imported chat say it used to run?",
      &[&["fly"], &["ams"], &["/healthz"], &["heroku"], &["iad"]],
    ),
  ];

  let mut passed = 0usize;
  let mut total_checks = 0usize;
  let mut any_stall = false;
  let mut turn_times = Vec::new();

  for (label, prompt, checks) in questions {
    let (reply, stalled, elapsed) = ask_turn(&engine, &mut rx, prompt).await;
    any_stall |= stalled;
    turn_times.push(elapsed.as_secs_f64());
    let low = reply.to_lowercase();
    let mut q_hits = 0usize;
    let mut missed = Vec::new();
    for alts in checks {
      total_checks += 1;
      if alts.iter().any(|needle| low.contains(needle)) {
        passed += 1;
        q_hits += 1;
      } else {
        missed.push(alts.join("/"));
      }
    }
    println!(
      "\n[{label}] ({:.1}s, stall={stalled}) checks={q_hits}/{}{}\n  Reply: {}",
      elapsed.as_secs_f64(),
      checks.len(),
      if missed.is_empty() {
        String::new()
      } else {
        format!(" MISSED: {missed:?}")
      },
      reply.replace('\n', " ")
    );
  }

  let chat = engine.lock();
  println!("\n=== Usage & Efficiency Summary ===");
  let mut q = chat
    .mem
    .db
    .prepare(
      "select kind, count(*), sum(input), sum(read), sum(output), sum(micros) from uses group by kind order by kind",
    )
    .unwrap();
  let rows: Vec<(String, i64, i64, i64, i64, i64)> = q
    .query_map([], |r| {
      Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?))
    })
    .unwrap()
    .map(Result::unwrap)
    .collect();
  let mut chat_in = 0i64;
  let mut chat_cached = 0i64;
  for (kind, calls, input, cached, output, micros) in &rows {
    let tot = input + cached;
    let pct = if tot > 0 {
      (*cached as f64 / tot as f64) * 100.0
    } else {
      0.0
    };
    if kind == "chat" {
      chat_in = *input;
      chat_cached = *cached;
    }
    println!(
      "  {kind:10}: {calls:2} calls | in={input:6} new + {cached:6} cached ({pct:5.1}% cache) | out={output:5} | ${:.4}",
      *micros as f64 / 1e6
    );
  }
  let looks: Vec<(String, i64, i64)> = chat
    .mem
    .db
    .prepare("select tool, count(*), sum(case when hits > 0 then 1 else 0 end) from looks group by tool")
    .unwrap()
    .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
    .unwrap()
    .map(Result::unwrap)
    .collect();
  println!("  memory tool calls: {looks:?}");
  let avg_s = turn_times.iter().sum::<f64>() / turn_times.len() as f64;
  let chat_cache_pct = if chat_in + chat_cached > 0 {
    (chat_cached as f64 / (chat_in + chat_cached) as f64) * 100.0
  } else {
    0.0
  };
  println!(
    "  RECALL: {passed}/{total_checks} ({:.1}%) | stalls={any_stall} | avg_turn={avg_s:.1}s | chat_cache={chat_cache_pct:.1}%",
    (passed as f64 / total_checks as f64) * 100.0
  );

  assert!(!any_stall, "normal turns must never stall on Wait::Summaries");
  assert_eq!(
    passed, total_checks,
    "expected 100% recall across all {total_checks} checks, got {passed}"
  );
}
