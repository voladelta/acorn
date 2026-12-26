//! Config
//! ======
//! Acorn's settings. Its dir ($ACORN_DIR, default ~/.acorn) holds
//! config.json; the chats are in `chats`/<id> (default <dir>/chats). Each
//! key of config.json may be set as ACORN_<KEY> instead; a path may start
//! with "~/". The LLM provider is configured via `llm_endpoint`,
//! `llm_api_key`, `llm_model`, and `llm_reasoning_effort` in config.json
//! (defaulting to DeepSeek `https://api.deepseek.com`, `deepseek-flash`,
//! `high`); no program the agent runs inherits the API key (`machine`).
//! The `budget` caps what every chat's calls spend a day (`chat::usage`).

use crate::effort::Effort;
use crate::model::Model;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::OnceLock;

/// The bytes past which a chat's view merges to half (`memory` HIGH): 2 MB
/// at most, ~500k tokens, fits a 1M context window (a recall eval: 83% at
/// 128 KB, 100% at 2 MB); less, if set, down to 32 KB: a line is up to
/// `memory::NODE` bytes and a view merges whole lines only, so one set to
/// a few lines' bytes would stay over them.
const MOST_VIEW: usize = 2_000_000;
const LEAST_VIEW: usize = 32_000;

/// The `view` setting, as bytes: within LEAST_VIEW and MOST_VIEW; none or
/// not a number: MOST_VIEW.
fn view(set: &str) -> usize {
  let bytes = set.trim().parse().ok().filter(|&v: &usize| v > 0);
  bytes.map_or(MOST_VIEW, |v| v.clamp(LEAST_VIEW, MOST_VIEW))
}

/// Default Responses API base URL (DeepSeek).
pub const DEFAULT_ENDPOINT: &str = "https://api.deepseek.com";
/// Environment overrides for LLM settings (config.json keys are the
/// lowercase suffixes without `ACORN_`).
pub const ENDPOINT_VAR: &str = "ACORN_LLM_ENDPOINT";
pub const KEY_VAR: &str = "ACORN_LLM_API_KEY";
pub const MODEL_VAR: &str = "ACORN_LLM_MODEL";
pub const EFFORT_VAR: &str = "ACORN_LLM_REASONING_EFFORT";
const EXA_KEY_ALIAS: &str = "ACORN_EXA_API_KEY";
/// The web server's token, when its host hands one in (`acorn-host`).
pub const TOKEN_VAR: &str = "ACORN_TOKEN";

#[derive(Clone, Debug)]
pub struct Config {
  /// $ACORN_DIR: config.json.
  pub dir: PathBuf,
  /// Where the chats live, a dir each by id, and Acorn's.
  pub chats: PathBuf,
  pub chat: String,
  /// Where the agents' tools work: work/main (Acorn), work/<Name>.
  pub work: PathBuf,
  /// A file appended to every system prompt.
  pub rules: Option<PathBuf>,
  /// A shell command run after each turn.
  pub after: String,
  /// Base URL (or full `/responses` URL) of the Responses API provider.
  pub llm_endpoint: String,
  /// API key sent as `Authorization: Bearer <key>` to the Responses API.
  pub llm_api_key: String,
  /// Default model id sent to the Responses API.
  pub llm_model: Model,
  /// Default reasoning effort for Acorn's turns.
  pub llm_reasoning_effort: Effort,
  /// What every compaction runs on, a chat's and an import's alike.
  pub compactor: Effort,
  /// What agents run on when they have no explicit effort (none: high).
  pub agents: Option<Effort>,
  pub view: usize,
  /// USD every chat's calls may spend together a day, here (none: no cap).
  pub budget: Option<f64>,
}

static CONFIG: OnceLock<Config> = OnceLock::new();

/// The config, read once.
pub fn get() -> &'static Config {
  CONFIG.get_or_init(|| Config::load().unwrap_or_else(|err| panic!("config: {err}")))
}

/// For tests: a config of its own, set before any read.
pub fn set(config: Config) {
  let _ = CONFIG.set(config);
}

impl Config {
  pub fn load() -> Result<Config, String> {
    let dir = expand(&std::env::var("ACORN_DIR").unwrap_or_else(|_| "~/.acorn".into()));
    let file: HashMap<String, serde_json::Value> = std::fs::read_to_string(dir.join("config.json"))
      .ok()
      .map(|text| serde_json::from_str(&text).map_err(|e| format!("config.json: {e}")))
      .transpose()?
      .unwrap_or_default();
    let get = |key: &str, def: &str| -> String {
      std::env::var(format!("ACORN_{}", key.to_uppercase()))
        .ok()
        .or_else(|| {
          file
            .get(key)
            .map(|v| v.as_str().map_or_else(|| v.to_string(), str::to_string))
        })
        .unwrap_or_else(|| def.to_string())
    };
    let chat = get("chat", "default");
    if chat.is_empty() || !chat.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') {
      return Err(format!("chat is a name of letters, digits, _ and -: {chat:?}"));
    }
    let agents = get("agents", "");
    let rules = get("rules", "");
    let llm_endpoint = {
      let raw = get("llm_endpoint", DEFAULT_ENDPOINT);
      let trimmed = raw.trim();
      if trimmed.is_empty() {
        DEFAULT_ENDPOINT.to_string()
      } else {
        trimmed.to_string()
      }
    };
    let llm_api_key = get("llm_api_key", "").trim().to_string();
    let llm_model = {
      let raw = get("llm_model", crate::model::DEFAULT);
      let trimmed = raw.trim();
      if trimmed.is_empty() {
        Model::default()
      } else {
        Model::new(trimmed)
      }
    };
    let llm_reasoning_effort = run(
      "llm_reasoning_effort",
      &get("llm_reasoning_effort", Effort::High.as_str()),
    )?;
    Ok(Config {
      chats: expand(&get("chats", &format!("{}/chats", dir.display()))),
      work: expand(&get("work", &format!("{}/work", dir.display()))),
      rules: (!rules.is_empty()).then(|| expand(&rules)),
      after: get("after", ""),
      llm_endpoint,
      llm_api_key,
      llm_model,
      llm_reasoning_effort,
      compactor: run("compactor", &get("compactor", "low"))?,
      agents: if agents.is_empty() {
        None
      } else {
        Some(run("agents", &agents)?)
      },
      view: view(&get("view", "")),
      budget: budget(&get("budget", ""))?,
      chat,
      dir,
    })
  }

  /// Full `/responses` URL derived from `llm_endpoint`.
  pub fn responses_url(&self) -> String {
    responses_url(&self.llm_endpoint)
  }

  /// DeepSeek OCR endpoint (`/v1/tools/ocr`) when `llm_endpoint` targets DeepSeek.
  pub fn ocr_url(&self) -> Option<String> {
    ocr_url(&self.llm_endpoint)
  }
}

pub fn responses_url(endpoint: &str) -> String {
  let base = endpoint.trim().trim_end_matches('/');
  if base.ends_with("/responses") {
    base.to_string()
  } else {
    format!("{base}/responses")
  }
}

pub fn ocr_url(endpoint: &str) -> Option<String> {
  let parsed = reqwest::Url::parse(endpoint.trim()).ok()?;
  let host = parsed.host_str()?;
  if host != "api.deepseek.com" && !host.ends_with(".deepseek.com") {
    return None;
  }
  let base = endpoint
    .trim()
    .trim_end_matches('/')
    .strip_suffix("/responses")
    .unwrap_or_else(|| endpoint.trim().trim_end_matches('/'))
    .trim_end_matches('/');
  if base.ends_with("/v1") {
    Some(format!("{base}/tools/ocr"))
  } else {
    Some(format!("{base}/v1/tools/ocr"))
  }
}

/// The variables Acorn's own keys may be in, kept from every program the
/// agent runs (`machine`): the LLM API key, Jev's, Exa's, the server's
/// token, and each bridge's.
pub fn hidden() -> Vec<&'static str> {
  let mut all = vec![
    KEY_VAR,
    crate::decide::KEY_VAR,
    crate::web::KEY_VAR,
    EXA_KEY_ALIAS,
    TOKEN_VAR,
  ];
  all.extend(crate::bridge::all().iter().flat_map(|b| b.secrets()));
  all
}

/// A key by its variable's name: the environment, else config.json's
/// lowercase key, read now. Exa also accepts ACORN_EXA_API_KEY.
pub fn secret(name: &str) -> Result<String, String> {
  secret_in(&get().dir, name)
}

fn secret_in(dir: &std::path::Path, name: &str) -> Result<String, String> {
  let alias = (name == crate::web::KEY_VAR).then_some(EXA_KEY_ALIAS);
  if let Some(key) = std::iter::once(name)
    .chain(alias)
    .find_map(|var| std::env::var(var).ok().filter(|k| !k.trim().is_empty()))
  {
    return Ok(key.trim().to_string());
  }
  let file = dir.join("config.json");
  let file: HashMap<String, serde_json::Value> = match std::fs::read_to_string(&file) {
    Ok(text) => serde_json::from_str(&text).map_err(|e| format!("config.json: {e}"))?,
    Err(_) => HashMap::new(),
  };
  file
    .get(&name.to_lowercase())
    .and_then(|v| v.as_str())
    .map(str::trim)
    .filter(|k| !k.is_empty())
    .map(str::to_string)
    .ok_or_else(|| format!("no key: set {name}, or {} in config.json", name.to_lowercase()))
}

/// A path, "~/" as home.
pub fn expand(path: &str) -> PathBuf {
  path
    .strip_prefix("~/")
    .map_or_else(|| PathBuf::from(path), |rest| home().join(rest))
}

pub fn home() -> PathBuf {
  std::env::var_os("HOME").map_or_else(|| PathBuf::from("/"), PathBuf::from)
}

/// A daily budget in USD: none if empty or 0.
fn budget(text: &str) -> Result<Option<f64>, String> {
  match text.trim().trim_start_matches('$') {
    "" => Ok(None),
    usd => match usd.parse::<f64>() {
      Ok(usd) if usd.is_finite() && usd >= 0.0 => Ok(Some(usd).filter(|&u| u > 0.0)),
      _ => Err(format!("budget is USD a day, as 5 or 0.5: {text}")),
    },
  }
}

fn run(key: &str, text: &str) -> Result<Effort, String> {
  Effort::parse(text.trim()).ok_or_else(|| format!("{key} is no effort offered here: {text}"))
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn a_view_is_set_within_its_bounds() {
    for (set, bytes) in [
      ("", MOST_VIEW),
      ("0", MOST_VIEW),
      ("lots", MOST_VIEW),
      ("600", LEAST_VIEW),
      ("128000", 128_000),
      (" 128000 ", 128_000),
      ("9000000", MOST_VIEW),
    ] {
      assert_eq!(view(set), bytes, "{set:?}");
    }
  }

  #[test]
  fn endpoint_urls_normalize_responses_and_deepseek_ocr() {
    assert_eq!(
      responses_url("https://api.deepseek.com"),
      "https://api.deepseek.com/responses"
    );
    assert_eq!(
      responses_url("https://api.deepseek.com/"),
      "https://api.deepseek.com/responses"
    );
    assert_eq!(
      responses_url("https://api.deepseek.com/responses"),
      "https://api.deepseek.com/responses"
    );
    assert_eq!(
      responses_url("https://api.openai.com/v1/"),
      "https://api.openai.com/v1/responses"
    );
    assert_eq!(
      ocr_url("https://api.deepseek.com").as_deref(),
      Some("https://api.deepseek.com/v1/tools/ocr")
    );
    assert_eq!(
      ocr_url("https://api.deepseek.com/v1/responses").as_deref(),
      Some("https://api.deepseek.com/v1/tools/ocr")
    );
    assert_eq!(ocr_url("https://api.openai.com/v1"), None);
  }

  #[tokio::test(flavor = "multi_thread")]
  async fn no_program_the_agent_runs_sees_acorn_secrets() {
    let test = "config::tests::no_program_the_agent_runs_sees_acorn_secrets";
    if std::env::var_os("ACORN_TEST_TOKEN_CHILD").is_none() {
      let dir = tempfile::tempdir().unwrap();
      let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", test, "--nocapture"])
        .env("ACORN_TEST_TOKEN_CHILD", "1")
        .env(KEY_VAR, "test-llm-key")
        .env(TOKEN_VAR, "test-server-token")
        .env_remove(crate::web::KEY_VAR)
        .env(EXA_KEY_ALIAS, "test-exa-key")
        .env("ACORN_DIR", dir.path())
        .output()
        .unwrap();
      let said = String::from_utf8_lossy(&out.stdout);
      assert!(
        out.status.success() && said.contains("1 passed"),
        "{said}{}",
        String::from_utf8_lossy(&out.stderr)
      );
      return;
    }
    assert_eq!(std::env::var(KEY_VAR).unwrap(), "test-llm-key");
    assert_eq!(std::env::var(TOKEN_VAR).unwrap(), "test-server-token");
    assert_eq!(secret(crate::web::KEY_VAR).unwrap(), "test-exa-key");
    let dir = tempfile::tempdir().unwrap();
    let ran = crate::machine::shell(
      "if [ -n \"${ACORN_LLM_API_KEY+x}${ACORN_TOKEN+x}${ACORN_EXA_API_KEY+x}\" ]; then echo inherited; else echo absent; fi",
      dir.path(),
      10_000.0,
      tokio_util::sync::CancellationToken::new(),
    )
    .await
    .unwrap();
    assert_eq!(ran.code(), 0);
    assert_eq!(ran.tails(), ("absent\n".into(), String::new()));
  }

  #[test]
  fn a_budget_is_usd_a_day_or_none() {
    assert_eq!(budget(""), Ok(None));
    assert_eq!(budget("0"), Ok(None));
    assert_eq!(budget(" 5 "), Ok(Some(5.0)));
    assert_eq!(budget("$0.5"), Ok(Some(0.5)));
    assert!(budget("-1").is_err() && budget("five").is_err() && budget("inf").is_err());
  }

  #[test]
  fn a_secret_comes_from_the_file_as_it_is_now() {
    let dir = tempfile::tempdir().unwrap();
    let name = "ACORN_TEST_SECRET_UNSET";
    assert!(
      secret_in(dir.path(), name)
        .unwrap_err()
        .contains("acorn_test_secret_unset")
    );
    std::fs::write(dir.path().join("config.json"), r#"{"acorn_test_secret_unset": " k1 "}"#).unwrap();
    assert_eq!(secret_in(dir.path(), name).unwrap(), "k1");
    std::fs::write(dir.path().join("config.json"), r#"{"acorn_test_secret_unset": "k2"}"#).unwrap();
    assert_eq!(secret_in(dir.path(), name).unwrap(), "k2");
  }
}
