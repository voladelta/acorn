//! One Acorn engine shared by the web client, timers and bridges.
use super::Engine;
use crate::{config, wire::Event};
use parking_lot::Mutex;
use std::{
  path::PathBuf,
  sync::{Arc, OnceLock},
};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

pub type Heard = UnboundedSender<(String, Event)>;
static HEARD: OnceLock<Heard> = OnceLock::new();
static OPEN: Mutex<Option<Arc<Engine>>> = Mutex::new(None);
static TAPS: Mutex<Vec<UnboundedSender<Event>>> = Mutex::new(Vec::new());

pub fn listen(heard: Heard) -> bool {
  HEARD.set(heard).is_ok()
}
pub fn tap() -> UnboundedReceiver<Event> {
  let (tx, rx) = unbounded_channel();
  TAPS.lock().push(tx);
  rx
}
pub(super) fn tapped(ev: &Event) {
  TAPS.lock().retain(|t| t.send(ev.clone()).is_ok());
}
pub fn dir() -> PathBuf {
  let cfg = config::get();
  cfg.chats.join(&cfg.chat)
}
pub(super) fn database() -> PathBuf {
  dir().join("chat.db")
}
pub fn get() -> Option<Arc<Engine>> {
  OPEN.try_lock()?.clone()
}
pub fn ready() -> Option<Arc<Engine>> {
  let mut slot = OPEN.lock();
  if slot.is_none() {
    let heard = HEARD.get()?;
    let id = config::get().chat.clone();
    match Engine::start(&dir(), id.clone(), true, heard.clone()) {
      Ok(engine) => *slot = Some(engine),
      Err(err) => {
        let _ = heard.send((id, Event::Note(format!("Acorn can't open its chat: {err:#}"))));
      }
    }
  }
  slot.clone()
}
pub fn open_all() {
  ready();
  crate::timers::start();
  crate::bridge::start();
}
