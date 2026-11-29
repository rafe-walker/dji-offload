//! Prices, the usage log and the budget guard. Spend is *estimated* from the
//! token counts the API reports; Console billing is the source of truth.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

/// Token counts from one response's `usage`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Usage {
    /// Uncached input after the last cache breakpoint.
    pub input: u64,
    pub output: u64,
    /// Tokens written to the cache (all lifetimes).
    pub cache_write: u64,
    /// Of `cache_write`, the part with the 1-hour lifetime.
    pub cache_write_1h: u64,
    pub cache_read: u64,
}

impl Usage {
    pub fn prompt_tokens(&self) -> u64 {
        self.input + self.cache_write + self.cache_read
    }
}

/// USD per million tokens.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Price {
    pub input: f64,
    pub write_5m: f64,
    pub write_1h: f64,
    pub read: f64,
    pub output: f64,
}

/// From the Anthropic pricing page (checked 2026-11-28). Haiku 5.5 is tiered:
/// prompts over 100K tokens pay 5x. Unknown models are priced as Opus, so the
/// guard errs on the high side.
pub fn price_for(model: &str, prompt_tokens: u64) -> (Price, bool) {
    let m = model.to_ascii_lowercase();
    if m.contains("haiku-5-5") {
        let p = if prompt_tokens > 100_000 {
            Price {
                input: 0.50,
                write_5m: 0.625,
                write_1h: 1.00,
                read: 0.05,
                output: 2.50,
            }
        } else {
            Price {
                input: 0.10,
                write_5m: 0.125,
                write_1h: 0.20,
                read: 0.01,
                output: 0.50,
            }
        };
        (p, true)
    } else if m.contains("sonnet-5-5") {
        (
            Price {
                input: 2.0,
                write_5m: 2.5,
                write_1h: 4.0,
                read: 0.10,
                output: 10.0,
            },
            true,
        )
    } else {
        (
            Price {
                input: 4.0,
                write_5m: 5.0,
                write_1h: 8.0,
                read: 0.20,
                output: 20.0,
            },
            m.contains("opus-5-5"),
        )
    }
}

/// Dollars for one response. The Batch API is half price.
pub fn cost(model: &str, u: &Usage, batch: bool) -> f64 {
    let (p, _) = price_for(model, u.prompt_tokens());
    let w1 = u.cache_write_1h.min(u.cache_write);
    let w5 = u.cache_write - w1;
    let c = (u.input as f64 * p.input
        + w5 as f64 * p.write_5m
        + w1 as f64 * p.write_1h
        + u.cache_read as f64 * p.read
        + u.output as f64 * p.output)
        / 1e6;
    if batch { c * 0.5 } else { c }
}

pub fn csv_path(home: &Path) -> PathBuf {
    home.join("ai-usage.csv")
}

const HEADER: &str = "timestamp,month,model,kind,input_tokens,cache_write_tokens,cache_read_tokens,output_tokens,cost_usd,batch";

pub fn month_now() -> String {
    chrono::Local::now().format("%Y-%m").to_string()
}

/// Append one response to the usage log. Returns its cost.
pub fn log(home: &Path, model: &str, kind: &str, u: &Usage, batch: bool) -> Result<f64> {
    let c = cost(model, u, batch);
    let p = csv_path(home);
    fs::create_dir_all(home)?;
    let fresh = !p.exists();
    let mut f = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&p)
        .with_context(|| format!("opening {}", p.display()))?;
    if fresh {
        writeln!(f, "{HEADER}")?;
    }
    let safe = |s: &str| {
        s.chars()
            .filter(|c| c.is_ascii_alphanumeric() || "-._".contains(*c))
            .collect::<String>()
    };
    writeln!(
        f,
        "{},{},{},{},{},{},{},{},{:.6},{}",
        chrono::Local::now().to_rfc3339(),
        month_now(),
        safe(model),
        safe(kind),
        u.input,
        u.cache_write,
        u.cache_read,
        u.output,
        c,
        u8::from(batch)
    )?;
    Ok(c)
}

/// Estimated spend and number of calls in a month (`YYYY-MM`).
pub fn month_spend(home: &Path, month: &str) -> (f64, usize) {
    let text = fs::read_to_string(csv_path(home)).unwrap_or_default();
    let mut total = 0.0;
    let mut n = 0;
    for line in text.lines().skip(1) {
        let f: Vec<&str> = line.split(',').collect();
        if f.len() >= 9 && f[1] == month {
            total += f[8].parse::<f64>().unwrap_or(0.0);
            n += 1;
        }
    }
    (total, n)
}

/// Refuse a call that would break a budget. `worst` is the estimated cost of
/// the call including a full-length answer.
pub fn guard(home: &Path, month: &str, worst: f64, monthly: f64, per_run: f64) -> Result<()> {
    if worst > per_run {
        bail!(
            "this request is estimated at ${worst:.2}, over the per-run limit of ${per_run:.2} (change it with `dji-offload set ai-per-run-budget`)"
        );
    }
    let (spent, _) = month_spend(home, month);
    if spent + worst > monthly {
        bail!(
            "this month's AI spend is about ${spent:.2} of the ${monthly:.2} budget, and this request would add about ${worst:.2}, so it was not sent (raise it with `dji-offload set ai-monthly-budget`)"
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prices_follow_the_table() {
        let u = Usage {
            input: 1_000_000,
            output: 1_000_000,
            cache_write: 0,
            cache_write_1h: 0,
            cache_read: 0,
        };
        // haiku under the 100K-token tier
        let small = Usage {
            input: 50_000,
            output: 50_000,
            ..Default::default()
        };
        assert!((cost("claude-haiku-5-5", &small, false) - 0.03).abs() < 1e-9);
        assert!((cost("claude-sonnet-5-5", &u, false) - 12.0).abs() < 1e-9);
        assert!((cost("claude-opus-5-5", &u, false) - 24.0).abs() < 1e-9);
        assert!((cost("claude-sonnet-5-5", &u, true) - 6.0).abs() < 1e-9);
        // haiku over 100K prompt tokens pays the higher tier
        let big = Usage {
            input: 200_000,
            output: 0,
            ..Default::default()
        };
        assert!((cost("claude-haiku-5-5", &big, false) - 0.10).abs() < 1e-9);
        // cache writes and reads
        let c = Usage {
            input: 0,
            output: 0,
            cache_write: 1_000_000,
            cache_write_1h: 0,
            cache_read: 1_000_000,
        };
        assert!((cost("claude-sonnet-5-5", &c, false) - 2.6).abs() < 1e-9);
        // unknown models are priced high
        assert_eq!(price_for("claude-future-9", 1).0.input, 4.0);
        assert!(!price_for("claude-future-9", 1).1);
    }

    #[test]
    fn log_sums_by_month_and_guard_refuses() {
        let d = tempfile::tempdir().unwrap();
        let u = Usage {
            input: 500_000,
            output: 100_000,
            ..Default::default()
        };
        let c = log(d.path(), "claude-sonnet-5-5", "pick", &u, false).unwrap();
        assert!((c - 2.0).abs() < 1e-9);
        log(d.path(), "claude-sonnet-5-5", "pick", &u, true).unwrap();
        let text = fs::read_to_string(csv_path(d.path())).unwrap();
        assert!(text.starts_with("timestamp,month,model"));
        assert_eq!(text.lines().count(), 3);
        let (s, n) = month_spend(d.path(), &month_now());
        assert_eq!(n, 2);
        assert!((s - 3.0).abs() < 1e-6, "{s}");
        assert_eq!(month_spend(d.path(), "1999-01"), (0.0, 0));
        assert!(guard(d.path(), &month_now(), 0.5, 150.0, 2.0).is_ok());
        let e = guard(d.path(), &month_now(), 0.5, 3.2, 2.0)
            .unwrap_err()
            .to_string();
        assert!(e.contains("budget") && e.contains("not sent"), "{e}");
        let e = guard(d.path(), &month_now(), 2.5, 150.0, 2.0)
            .unwrap_err()
            .to_string();
        assert!(e.contains("per-run"), "{e}");
    }
}
