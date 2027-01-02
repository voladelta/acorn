//! Bridges bring other channels and tools to the same Acorn chat.
use crate::ai::{Out, Spec};

use futures_util::future::BoxFuture;
use parking_lot::RwLock;
use serde_json::Value;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

pub trait Bridge: Send + Sync + 'static {
  fn id(&self) -> &'static str;
  fn prompt(&self) -> String {
    String::new()
  }
  fn specs(&self) -> Vec<Spec>;
  /// One of those tools called.
  fn call(&self, name: String, input: Value, cancel: CancellationToken) -> BoxFuture<'static, Out>;
  /// Its work begun, once the chats are open (on the runtime).
  fn start(self: Arc<Self>);
  /// The variables its keys may be in, kept from every program the
  /// agent runs (`config::hidden`).
  fn secrets(&self) -> Vec<&'static str> {
    Vec::new()
  }
}

static BRIDGES: RwLock<Vec<Arc<dyn Bridge>>> = RwLock::new(Vec::new());

pub fn add(bridge: Arc<dyn Bridge>) -> bool {
  let id = bridge.id();
  let mut all = BRIDGES.write();
  if all.iter().any(|b| b.id() == id) {
    return false;
  }
  all.push(bridge);
  true
}

/// Every bridge added.
pub fn all() -> Vec<Arc<dyn Bridge>> {
  BRIDGES.read().clone()
}

/// Each bridge's work begun.
pub(crate) fn start() {
  for bridge in all() {
    bridge.start();
  }
}
