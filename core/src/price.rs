//! Model API rates. Costs are recorded in micro-USD.
//!
//! DeepSeek models follow DeepSeek's published peak/off-peak rates; other
//! Responses API providers record token counts with zero estimated USD cost.

use crate::model::Model;
use chrono::{DateTime, Datelike, Timelike, Utc, Weekday};

/// DeepSeek OCR API list price: $0.225 per 1,000 pages = 225 micro-USD/page.
pub const OCR_PAGE_MICROS: u64 = 225;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Usage {
  pub input: u64,
  pub write: u64,
  pub read: u64,
  pub output: u64,
}

/// DeepSeek peak hours: 01:00–04:00 and 06:00–10:00 UTC, Monday–Friday.
fn deepseek_peak(at: DateTime<Utc>) -> bool {
  let weekday = !matches!(at.weekday(), Weekday::Sat | Weekday::Sun);
  let hour = at.hour();
  weekday && ((1..4).contains(&hour) || (6..10).contains(&hour))
}

/// Rate in milli-USD per million tokens: new input, cached input, output.
fn rate(model: &Model, at: DateTime<Utc>) -> (u64, u64, u64) {
  let peak = deepseek_peak(at);
  let name = model.name().rsplit('/').next().unwrap_or(model.name());
  if matches!(name, "deepseek-flash" | "deepseek-v4-flash-vision-exp")
    || name.starts_with("deepseek-v4-flash")
    || name.starts_with("deepseek-v4.1-flash")
    || name.starts_with("deepseek-v4p1-flash")
  {
    if peak { (300, 6, 1_200) } else { (150, 3, 600) }
  } else if name.starts_with("deepseek-v4-pro") {
    if peak { (1_320, 44, 3_960) } else { (660, 22, 1_980) }
  } else {
    (0, 0, 0)
  }
}

pub fn cost(model: &Model, usage: Usage, at: DateTime<Utc>) -> u64 {
  let (input, cached, output) = rate(model, at);
  let total = (u128::from(usage.input) + u128::from(usage.write)) * u128::from(input)
    + u128::from(usage.read) * u128::from(cached)
    + u128::from(usage.output) * u128::from(output);
  u64::try_from(total.div_ceil(1_000)).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn deepseek_rates_apply_peak_and_off_peak_windows() {
    // Wednesday 02:00 UTC: peak
    let peak = "2026-12-23T02:00:00Z".parse().unwrap();
    // Wednesday 12:00 UTC: off-peak
    let off = "2026-12-23T12:00:00Z".parse().unwrap();
    // Saturday 02:00 UTC: off-peak (weekend)
    let weekend = "2026-12-26T02:00:00Z".parse().unwrap();
    let usage = Usage {
      input: 1_000_000,
      read: 1_000_000,
      output: 1_000_000,
      ..Usage::default()
    };
    let flash = Model::default();
    let pro = Model::new("deepseek-v4-pro");
    let other = Model::new("gpt-5.4");
    assert_eq!(cost(&flash, usage, peak), 1_506_000);
    assert_eq!(cost(&flash, usage, off), 753_000);
    assert_eq!(cost(&flash, usage, weekend), 753_000);
    assert_eq!(cost(&pro, usage, peak), 5_324_000);
    assert_eq!(cost(&pro, usage, off), 2_662_000);
    assert_eq!(cost(&other, usage, peak), 0);
  }
}
