//! The "agent in the loop" parts of the video toolkit, done by Claude through
//! the Anthropic API: look at the `see` contact sheets and the shot table,
//! choose shots and stills, write captions. Everything has a no-key fallback
//! (a heuristic picker), so nothing in the toolkit depends on this.
//!
//! Privacy: only frames, the compact shot table (heights, speeds, moves,
//! light) and the optional taste notes are sent. Never GPS coordinates,
//! parcel numbers, addresses or flight-folder names.

pub mod budget;
pub mod client;
pub mod cmd;
pub mod key;
pub mod pick;

use crate::config::Config;

pub const DEFAULT_FAST: &str = "claude-haiku-5-5";
pub const DEFAULT_SMART: &str = "claude-sonnet-5-5";
pub const DEFAULT_OPUS: &str = "claude-opus-5-5";

/// `fast`, `smart`, `haiku`, `sonnet`, `opus` or a full model id.
pub fn resolve_model(cfg: &Config, name: &str) -> String {
    match name.trim().to_ascii_lowercase().as_str() {
        "" | "smart" => cfg.ai_model_smart.clone(),
        "fast" => cfg.ai_model_fast.clone(),
        "haiku" => DEFAULT_FAST.into(),
        "sonnet" => DEFAULT_SMART.into(),
        "opus" => DEFAULT_OPUS.into(),
        other => other.to_string(),
    }
}

/// Like [`resolve_model`], but a name that is neither an alias nor a
/// `claude-…` id is refused, before anything is sent or spent.
pub fn resolve_model_checked(cfg: &Config, name: &str) -> anyhow::Result<String> {
    match name.trim().to_ascii_lowercase().as_str() {
        "" | "smart" | "fast" => Ok(resolve_model(cfg, name)),
        _ => normalise_model_setting(name).map_err(|_| anyhow::anyhow!("unknown model `{}`: use fast, smart, haiku, sonnet, opus or a Claude model id like claude-sonnet-5-5", name.trim())),
    }
}

/// `ai` setting: "on", "off", or "auto" (on only when a key exists).
pub fn enabled(cfg: &Config, has_key: bool) -> bool {
    match cfg.ai.as_str() {
        "off" => false,
        "on" => true,
        _ => has_key,
    }
}

/// A model name from a setting: an alias or a `claude-…` id.
pub fn normalise_model_setting(v: &str) -> anyhow::Result<String> {
    let id = match v.trim().to_ascii_lowercase().as_str() {
        "haiku" => DEFAULT_FAST.to_string(),
        "sonnet" => DEFAULT_SMART.to_string(),
        "opus" => DEFAULT_OPUS.to_string(),
        s if s.starts_with("claude-") && s.len() < 80 && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.' || c == '_') => s.to_string(),
        _ => anyhow::bail!("use haiku, sonnet, opus or a full model id like claude-sonnet-5-5"),
    };
    Ok(id)
}

#[cfg(test)]
mod tests;
