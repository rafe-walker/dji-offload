//! A small Messages API client on `ureq`: image blocks, a cached system
//! prompt, a forced tool call for structured JSON, retries, plain errors.

use std::io::Read;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};

use super::budget::Usage;
use super::key::redact;

pub const API_BASE: &str = "https://api.anthropic.com";
const VERSION: &str = "2023-06-01";
/// Images above this many pixels are scaled down first (saves input tokens).
pub const MAX_PIXELS: f64 = 1_500_000.0;
pub const MAX_EDGE: u32 = 1568;

pub enum Block {
    Text(String),
    /// A JPEG, with its size for the token estimate.
    Image {
        jpeg: Vec<u8>,
        w: u32,
        h: u32,
    },
}

pub struct Tool {
    pub name: &'static str,
    pub description: &'static str,
    pub schema: Value,
}

pub struct Req {
    pub model: String,
    pub max_tokens: u32,
    /// Stable instructions; marked for prompt caching.
    pub system: String,
    pub blocks: Vec<Block>,
    /// With a tool, the model must call it and its `input` is the JSON answer.
    pub tool: Option<Tool>,
}

impl Req {
    /// The Messages API body (also the `params` of a batch request).
    pub fn body(&self) -> Value {
        let content: Vec<Value> = self
            .blocks
            .iter()
            .map(|b| match b {
                Block::Text(t) => json!({"type": "text", "text": t}),
                Block::Image { jpeg, .. } => json!({"type": "image", "source": {"type": "base64", "media_type": "image/jpeg", "data": b64(jpeg)}}),
            })
            .collect();
        let mut v = json!({
            "model": self.model,
            "max_tokens": self.max_tokens,
            "system": [{"type": "text", "text": self.system, "cache_control": {"type": "ephemeral"}}],
            "messages": [{"role": "user", "content": content}],
        });
        if let Some(t) = &self.tool {
            v["tools"] =
                json!([{"name": t.name, "description": t.description, "input_schema": t.schema}]);
            v["tool_choice"] = json!({"type": "tool", "name": t.name});
        }
        v
    }

    /// Input tokens, estimated: text at ~3.5 characters a token (a little
    /// high on purpose), images at width x height / 750.
    pub fn estimate_input_tokens(&self) -> u64 {
        let mut chars = self.system.len();
        let mut img = 0f64;
        for b in &self.blocks {
            match b {
                Block::Text(t) => chars += t.len(),
                Block::Image { w, h, .. } => {
                    img += (*w as f64 * *h as f64 / 750.0)
                        .min(1600.0_f64.max(*w as f64 * *h as f64 / 750.0))
                }
            }
        }
        if let Some(t) = &self.tool {
            chars += t.schema.to_string().len() + t.description.len() + 200;
        }
        (chars as f64 / 3.5 + img).ceil() as u64
    }

    pub fn image_bytes(&self) -> usize {
        self.blocks
            .iter()
            .map(|b| {
                if let Block::Image { jpeg, .. } = b {
                    jpeg.len()
                } else {
                    0
                }
            })
            .sum()
    }
}

/// The parts of a reply the toolkit uses.
#[derive(Debug, Clone)]
pub struct Reply {
    /// The forced tool call's `input`, when a tool was used.
    pub json: Option<Value>,
    /// All text blocks, joined.
    pub text: String,
    pub usage: Usage,
    pub stop_reason: String,
}

pub struct Client {
    key: String,
    base: String,
    agent: ureq::Agent,
    /// First wait before a retry; doubles each time.
    pub backoff_ms: u64,
    pub max_attempts: u32,
}

impl std::fmt::Debug for Client {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Client {{ base: {}, key: [hidden] }}", self.base)
    }
}

impl Client {
    pub fn new(key: &str) -> Client {
        Client::with_base(key, API_BASE)
    }

    pub fn with_base(key: &str, base: &str) -> Client {
        let mut b = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(240)))
            .timeout_connect(Some(Duration::from_secs(20)))
            .http_status_as_error(false);
        if base.starts_with("http://") {
            b = b.proxy(None); // a local test server
        }
        Client {
            key: key.to_string(),
            base: base.trim_end_matches('/').to_string(),
            agent: b.build().into(),
            backoff_ms: 1000,
            max_attempts: 4,
        }
    }

    /// One call with retries. Returns the status and body of the final answer.
    fn call(&self, path: &str, body: Option<&Value>) -> Result<(u16, String)> {
        let url = format!("{}{}", self.base, path);
        let payload = body.map(serde_json::to_vec).transpose()?;
        let mut last = String::new();
        for attempt in 0..self.max_attempts {
            let sent = if let Some(p) = &payload {
                self.agent
                    .post(&url)
                    .header("x-api-key", &self.key)
                    .header("anthropic-version", VERSION)
                    .header("content-type", "application/json")
                    .send(&p[..])
            } else {
                self.agent
                    .get(&url)
                    .header("x-api-key", &self.key)
                    .header("anthropic-version", VERSION)
                    .call()
            };
            let wait = match sent {
                Ok(mut resp) => {
                    let status = resp.status().as_u16();
                    let retry_after = resp
                        .headers()
                        .get("retry-after")
                        .and_then(|v| v.to_str().ok())
                        .and_then(|s| s.trim().parse::<f64>().ok());
                    let mut text = String::new();
                    resp.body_mut()
                        .as_reader()
                        .take(256 << 20)
                        .read_to_string(&mut text)
                        .context("reading the API answer")?;
                    if !matches!(status, 429 | 500..=599) {
                        return Ok((status, text));
                    }
                    last = explain(status, &text, &self.key);
                    if attempt + 1 == self.max_attempts {
                        return Ok((status, text));
                    }
                    retry_after
                        .map(|s| Duration::from_millis((s.min(30.0) * 1000.0) as u64))
                        .unwrap_or(Duration::from_millis(self.backoff_ms << attempt))
                }
                Err(e) => {
                    last = format!("network problem: {}", redact(&e.to_string(), &self.key));
                    if attempt + 1 == self.max_attempts {
                        bail!("{last}");
                    }
                    Duration::from_millis(self.backoff_ms << attempt)
                }
            };
            std::thread::sleep(wait);
        }
        bail!("{last}")
    }

    /// POST JSON, return the parsed answer or a plain-words error.
    pub fn post_json(&self, path: &str, body: &Value) -> Result<Value> {
        let (status, text) = self.call(path, Some(body))?;
        self.parse(status, &text)
    }

    pub fn get_json(&self, path: &str) -> Result<Value> {
        let (status, text) = self.call(path, None)?;
        self.parse(status, &text)
    }

    pub fn get_text(&self, path: &str) -> Result<String> {
        let (status, text) = self.call(path, None)?;
        if status / 100 != 2 {
            bail!("{}", explain(status, &text, &self.key));
        }
        Ok(text)
    }

    fn parse(&self, status: u16, text: &str) -> Result<Value> {
        if status / 100 != 2 {
            bail!("{}", explain(status, text, &self.key));
        }
        serde_json::from_str(text).map_err(|_| anyhow!("the API sent something that is not JSON"))
    }

    pub fn send(&self, r: &Req) -> Result<Reply> {
        parse_message(&self.post_json("/v1/messages", &r.body())?)
    }
}

/// Standard base64 (RFC 4648) with padding.
pub fn b64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16
            | (*c.get(1).unwrap_or(&0) as u32) << 8
            | *c.get(2).unwrap_or(&0) as u32;
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        out.push(if c.len() > 1 {
            T[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if c.len() > 2 {
            T[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

/// A plain-words reason for a failed call. Never includes the key.
pub fn explain(status: u16, body: &str, key: &str) -> String {
    let msg = serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|v| {
            v.pointer("/error/message")
                .and_then(|m| m.as_str())
                .map(String::from)
        })
        .unwrap_or_default();
    let msg = redact(&msg, key);
    let short: String = msg.chars().take(200).collect();
    match status {
        401 => "API key rejected (401). Set a new one with `dji-offload set anthropic-key`.".into(),
        400 if msg.to_ascii_lowercase().contains("credit balance") => "monthly API credits used up: the API says the credit balance is too low. Add credits in the Claude Console, or wait for the monthly reset.".into(),
        400 => format!("the API rejected the request (400): {short}"),
        403 => format!("this API key is not allowed to do that (403): {short}"),
        404 => format!("not found (404): {short}. Check the model name with `dji-offload ai status`."),
        413 => "the request was too large for the API (413); try fewer clips".into(),
        429 => "rate limited (429) even after retrying; try again in a few minutes".into(),
        529 => "the API is overloaded (529) even after retrying; try again later".into(),
        500..=599 => format!("the API had a server problem ({status}) even after retrying"),
        _ => format!("unexpected answer from the API ({status}): {short}"),
    }
}

fn n(v: &Value, p: &str) -> u64 {
    v.pointer(p).and_then(|x| x.as_u64()).unwrap_or(0)
}

/// A Message object (from `/v1/messages` or a batch result line).
pub fn parse_message(v: &Value) -> Result<Reply> {
    let u = v.get("usage").cloned().unwrap_or(Value::Null);
    let usage = Usage {
        input: n(&u, "/input_tokens"),
        output: n(&u, "/output_tokens"),
        cache_write: n(&u, "/cache_creation_input_tokens"),
        cache_write_1h: n(&u, "/cache_creation/ephemeral_1h_input_tokens"),
        cache_read: n(&u, "/cache_read_input_tokens"),
    };
    let mut text = String::new();
    let mut json = None;
    for b in v
        .get("content")
        .and_then(|c| c.as_array())
        .into_iter()
        .flatten()
    {
        match b.get("type").and_then(|t| t.as_str()) {
            Some("text") => text += b.get("text").and_then(|t| t.as_str()).unwrap_or(""),
            Some("tool_use") if json.is_none() => json = b.get("input").cloned(),
            _ => {}
        }
    }
    let stop_reason = v
        .get("stop_reason")
        .and_then(|s| s.as_str())
        .unwrap_or("")
        .to_string();
    if stop_reason == "refusal" {
        bail!("the model declined to answer this request");
    }
    Ok(Reply {
        json,
        text,
        usage,
        stop_reason,
    })
}

/// Scale a sheet down if it is over ~1.5 MP, then encode it as a JPEG.
pub fn prepare_image(path: &std::path::Path) -> Result<Block> {
    let bytes = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    let img = image::load_from_memory(&bytes)
        .with_context(|| format!("{} is not a picture", path.display()))?;
    let (w, h) = (img.width(), img.height());
    let scale = (MAX_PIXELS / (w as f64 * h as f64))
        .sqrt()
        .min(MAX_EDGE as f64 / w.max(h) as f64)
        .min(1.0);
    let is_jpeg = bytes.starts_with(&[0xFF, 0xD8]);
    if scale >= 1.0 && is_jpeg {
        return Ok(Block::Image { jpeg: bytes, w, h });
    }
    let (nw, nh) = (
        ((w as f64 * scale).round() as u32).max(1),
        ((h as f64 * scale).round() as u32).max(1),
    );
    let rgb = if scale < 1.0 {
        image::imageops::resize(
            &img.to_rgb8(),
            nw,
            nh,
            image::imageops::FilterType::Lanczos3,
        )
    } else {
        img.to_rgb8()
    };
    let mut out = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 85).encode_image(&rgb)?;
    Ok(Block::Image {
        jpeg: out,
        w: rgb.width(),
        h: rgb.height(),
    })
}
