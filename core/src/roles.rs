//! Reusable freelancer presets. Running agents keep a snapshot, not a reference.
use crate::{config, effort::Effort, model::Model};
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::fs;

const MAX_WAY: &str = "You are the one the user and Acorn come to when it matters. Think it through before you answer: weigh the alternatives, check your reasoning, say how sure you are and what would change your mind. Answer plainly, the conclusion first.";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ContextMode {
  #[default]
  Brief,
  Chat,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Role {
  pub name: String,
  pub about: String,
  pub instructions: String,
  pub model: Option<Model>,
  pub effort: Option<Effort>,
  #[serde(default)]
  pub context: ContextMode,
}

pub fn valid_name(name: &str) -> bool {
  name.len() <= 64
    && name.starts_with(|c: char| c.is_ascii_alphabetic())
    && name
      .chars()
      .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
    && !["main", "acorn"].iter().any(|n| name.eq_ignore_ascii_case(n))
}

pub fn all() -> Result<Vec<Role>> {
  match fs::read(config::get().dir.join("roles.json")) {
    Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
    Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(vec![Role {
      name: "Max".into(),
      about: "Thoughtful expert".into(),
      instructions: MAX_WAY.into(),
      model: None,
      effort: Some(Effort::Max),
      context: ContextMode::Brief,
    }]),
    Err(e) => Err(e.into()),
  }
}

pub fn find(name: &str) -> Result<Role> {
  all()?
    .into_iter()
    .find(|r| r.name.eq_ignore_ascii_case(name.trim()))
    .ok_or_else(|| anyhow::anyhow!("Unknown role {name}. Use list_roles."))
}

pub fn list(query: &str) -> Result<String> {
  let query = query.to_lowercase();
  let roles: Vec<_> = all()?
    .into_iter()
    .filter(|r| {
      format!("{} {} {}", r.name, r.about, r.instructions)
        .to_lowercase()
        .contains(query.trim())
    })
    .collect();
  Ok(serde_json::to_string(&roles)?)
}

fn update(change: impl FnOnce(&mut Vec<Role>) -> Result<String>) -> Result<String> {
  static WRITE: parking_lot::Mutex<()> = parking_lot::Mutex::new(());
  let _guard = WRITE.lock();
  let mut roles = all()?;
  let said = change(&mut roles)?;
  let dir = &config::get().dir;
  fs::create_dir_all(dir)?;
  let tmp = dir.join("roles.json.tmp");
  fs::write(&tmp, serde_json::to_vec_pretty(&roles)?)?;
  fs::rename(tmp, dir.join("roles.json"))?;
  Ok(said)
}

pub fn save(mut role: Role) -> Result<String> {
  for field in [&mut role.name, &mut role.about, &mut role.instructions] {
    field.truncate(field.trim_end().len());
    field.drain(..field.len() - field.trim_start().len());
  }
  ensure!(
    valid_name(&role.name),
    "Use 1-64 letters, digits, - or _, starting with a letter; not main or Acorn."
  );
  ensure!(
    !role.about.is_empty() && !role.instructions.is_empty(),
    "Give about and instructions."
  );
  if let Some(model) = &role.model {
    role.model = Some(Model::parse(model.name()).ok_or_else(|| anyhow::anyhow!("Empty model."))?);
  }
  update(|roles| {
    let said = format!("Saved role {}.", role.name);
    if let Some(old) = roles.iter_mut().find(|r| r.name.eq_ignore_ascii_case(&role.name)) {
      *old = role;
    } else {
      roles.push(role);
    }
    Ok(said)
  })
}

pub fn remove(name: &str) -> Result<String> {
  update(|roles| {
    let len = roles.len();
    roles.retain(|r| !r.name.eq_ignore_ascii_case(name.trim()));
    ensure!(roles.len() != len, "Unknown role {name}.");
    Ok(format!("Removed role {name}."))
  })
}

pub fn prompt_summary() -> String {
  let Ok(roles) = all() else {
    return "Cannot read roles.json.\n".into();
  };
  let mut text = String::from("Freelancer roles (list_roles for details):\n");
  for role in roles.iter().take(24) {
    let about: String = role.about.chars().take(96).collect();
    let context = match role.context {
      ContextMode::Brief => "brief",
      ContextMode::Chat => "chat",
    };
    text.push_str(&format!("- {}: {about} ({context})\n", role.name));
  }
  text
}
