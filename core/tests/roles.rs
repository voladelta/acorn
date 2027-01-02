use acorn_core::{
  effort::Effort,
  memory::{AgentMeta, Memory},
  model::Model,
  roles::{self, ContextMode},
};

#[test]
fn presets_are_case_insensitive_and_old_logs_reopen_with_brief_context() {
  let dir = tempfile::tempdir().unwrap();
  // SAFETY: only test in this process, before config initialization.
  unsafe {
    std::env::set_var("ACORN_DIR", dir.path());
  }
  let mut max = roles::find("max").unwrap();
  assert_eq!(max.effort, Some(Effort::Max));
  assert_eq!(max.context, ContextMode::Brief);
  assert!(roles::prompt_summary().contains("(brief)"));
  max.name = "MAX".into();
  max.about = " Expert ".into();
  max.instructions = " Think carefully.\n".into();
  max.model = Some(Model::new("  "));
  assert!(roles::save(max.clone()).is_err());
  max.model = Some(Model::new(" test-model "));
  max.context = ContextMode::Chat;
  roles::save(max).unwrap();
  assert_eq!(roles::all().unwrap().len(), 1);
  let saved = roles::find("Max").unwrap();
  assert_eq!(saved.context, ContextMode::Chat);
  assert_eq!(saved.instructions, "Think carefully.");
  assert_eq!(saved.model, Some(Model::new("test-model")));
  assert!(roles::prompt_summary().contains("MAX: Expert (chat)"));
  roles::remove("max").unwrap();
  assert!(roles::all().unwrap().is_empty());
  let path = dir.path().join("chat.db");
  rusqlite::Connection::open(path).unwrap().execute_batch("create table agents(name text primary key,effort text,model text) without rowid;insert into agents values('Legacy','low','test');").unwrap();
  let mut mem = Memory::load(dir.path()).unwrap();
  let old = mem.agent_settings("Legacy");
  assert_eq!(old.effort, Some(Effort::Low));
  assert_eq!(old.context, ContextMode::Brief);
  let meta = AgentMeta {
    role: Some("Warren".into()),
    context: ContextMode::Chat,
    instructions: "Review carefully".into(),
    ..Default::default()
  };
  assert_eq!(mem.agent_new(None, &meta).unwrap(), "Warren");
  assert_eq!(mem.agent_new(None, &meta).unwrap(), "Warren-2");
  assert!(mem.agent_new(Some("main"), &meta).is_err());
  drop(mem);
  let mem = Memory::load(dir.path()).unwrap();
  assert_eq!(mem.agent_settings("Warren-2"), meta);
}
