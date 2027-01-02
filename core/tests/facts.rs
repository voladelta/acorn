//! Facts kept, corrected, forgotten and purged, in their own
//! test binary so setting `ACORN_DIR` happens before `config::get()` is
//! ever initialized in this process.

use acorn_core::facts;

const SECRET: &str = "hunter2-sk-live-0123456789";

fn on_disk(dir: &std::path::Path, text: &str) -> bool {
  std::fs::read_dir(dir)
    .unwrap()
    .flatten()
    .filter(|e| e.path().is_file())
    .any(|e| {
      let data = std::fs::read(e.path()).unwrap();
      data.windows(text.len()).any(|w| w == text.as_bytes())
    })
}

#[test]
fn facts_corrected_and_erased_on_forget() {
  let home = tempfile::tempdir().unwrap();
  // SAFETY: sole test in this binary, before any `config::get()` call.
  unsafe {
    std::env::set_var("ACORN_DIR", home.path().join("home"));
    std::env::set_var("ACORN_CHATS", home.path().join("chats"));
  }

  let fact = |subject: &str, predicate: &str, value: &str, many| facts::Fact {
    subject: subject.into(),
    predicate: predicate.into(),
    value: value.into(),
    many,
    chat: "main".into(),
    msg: 3,
  };
  assert!(
    facts::remember("main", fact("User", "editor", "vim", false))
      .unwrap()
      .contains("Kept")
  );
  // A legacy private row remains visible and can be corrected like a new fact.
  let db = rusqlite::Connection::open(home.path().join("home/facts.db")).unwrap();
  db.execute("update facts set owner = 'main' where id = 1", []).unwrap();
  assert!(facts::prompt("main").contains("vim"));
  assert!(!facts::prompt("other").contains("vim"));
  drop(db);
  let said = facts::remember("main", fact(" user ", "Editor", "Helix", false)).unwrap();
  assert!(said.contains("replaces #1 vim"), "{said}");
  facts::remember("main", fact("user", "language", "Rust", true)).unwrap();
  facts::remember("main", fact("user", "language", "Go", true)).unwrap();
  assert!(
    facts::remember("main", fact("user", "language", "Go", true))
      .unwrap()
      .starts_with("Already kept")
  );
  let main = facts::prompt("main");
  assert!(
    main.contains("user / editor: Helix")
      && main.contains("language: Rust")
      && main.contains("language: Go")
      && !main.contains("emacs"),
    "{main}"
  );
  facts::remember("main", fact("user", "password", SECRET, false)).unwrap();
  let id = facts::prompt("main")
    .lines()
    .find(|l| l.contains(SECRET))
    .and_then(|l| l[1..].split(' ').next()?.parse::<u64>().ok())
    .unwrap();
  facts::forget("main", id).unwrap();
  assert!(
    !on_disk(&home.path().join("home"), SECRET),
    "a fact forgotten is erased"
  );
  assert!(facts::prompt("nobody").contains("Helix") && !facts::prompt("nobody").contains("emacs"));

  // a purge by text forgets what holds it, of the facts an assistant sees
  facts::remember("main", fact("user", "password", SECRET, false)).unwrap();
  facts::remember("main", fact(&format!("Key {SECRET}"), "use", "the staging API", false)).unwrap();
  assert_eq!(facts::purge("main", SECRET).unwrap(), 2);
  assert_eq!(facts::purge("main", SECRET).unwrap(), 0);
  let main = facts::prompt("main");
  assert!(!main.to_lowercase().contains(&SECRET.to_lowercase()), "{main}");
  assert!(
    main.contains("Helix") && main.contains("language: Rust"),
    "the rest kept: {main}"
  );
  assert!(!on_disk(&home.path().join("home"), SECRET), "a fact purged is erased");
}
