//! Model
//! =====
//! The model id sent to the configured Responses API provider (default:
//! DeepSeek's `deepseek-flash`).

use crate::effort::Effort;
use serde::{Deserialize, Serialize};
use std::fmt;

pub const DEFAULT: &str = "deepseek-flash";

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Model(String);

impl Default for Model {
  fn default() -> Self {
    Self(DEFAULT.into())
  }
}

impl fmt::Display for Model {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    f.write_str(&self.0)
  }
}

impl Model {
  pub fn new(name: impl Into<String>) -> Self {
    Self(name.into())
  }

  pub fn name(&self) -> &str {
    &self.0
  }

  pub const fn default_effort(&self) -> Effort {
    Effort::High
  }

  pub fn parse(name: &str) -> Option<Self> {
    let name = name.trim();
    if name.is_empty() {
      return None;
    }
    Some(Self(name.to_string()))
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn defaults_to_deepseek_flash_and_accepts_any_provider_model() {
    assert_eq!(Model::default().name(), "deepseek-flash");
    assert_eq!(Model::default().default_effort(), Effort::High);
    assert_eq!(Model::parse(" deepseek-v4-pro ").unwrap().name(), "deepseek-v4-pro");
    assert_eq!(Model::parse("gpt-5.4").unwrap().name(), "gpt-5.4");
    assert_eq!(Model::parse("  "), None);
  }
}
