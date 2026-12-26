//! Effort
//! ======
//! How hard a call thinks. An assistant's effort is part of who it is.

use serde::{Deserialize, Serialize};

/// The reasoning effort sent to the Responses API provider.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Effort {
  None,
  Low,
  Medium,
  #[default]
  High,
  Max,
}

pub const EFFORTS: [Effort; 5] = [
  Effort::None,
  Effort::Low,
  Effort::Medium,
  Effort::High,
  Effort::Max,
];

impl Effort {
  pub const fn as_str(self) -> &'static str {
    match self {
      Effort::None => "none",
      Effort::Low => "low",
      Effort::Medium => "medium",
      Effort::High => "high",
      Effort::Max => "max",
    }
  }

  pub fn parse(s: &str) -> Option<Effort> {
    EFFORTS.into_iter().find(|e| e.as_str() == s)
  }
}

/// Every effort's name, as calls give them.
pub fn names() -> Vec<&'static str> {
  EFFORTS.map(Effort::as_str).to_vec()
}
