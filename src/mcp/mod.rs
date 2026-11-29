//! `dji-offload mcp`: a Model Context Protocol server over stdio, so Claude
//! (Claude Code, Claude Desktop, or Claude on this Mac) can work on the drone
//! footage directly.
//!
//! The wire format is JSON-RPC 2.0, one message per line (newline-delimited,
//! no embedded newlines), on stdin and stdout. Stdout carries protocol
//! messages and nothing else; every log line goes to stderr. It is written by
//! hand on serde_json: the surface needed (initialize, ping, tools/list,
//! tools/call, progress notifications) is small.
//!
//! Protocol versions: the server speaks 2025-11-25 and also answers clients
//! that ask for 2025-06-18, 2025-03-26 or 2024-11-05 (the tool shapes used
//! here are the same in all of them). A client asking for anything else is
//! told the latest version and may disconnect, as the lifecycle rules say.
//!
//! The tools (`tools.rs`) are thin wrappers over the same library functions
//! the command line uses. Costly or file-writing actions need `confirm: true`;
//! without it they say what would happen. Every path an argument names must
//! resolve inside the destination folder (or a `--root` given at start-up).

mod tools;

use std::io::{self, BufRead, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Result, bail};
use serde_json::{Value, json};

pub use tools::Ctx;

/// The newest protocol revision this server implements.
pub const LATEST: &str = "2025-11-25";
/// Every revision it will answer with when the client asks for it.
pub const SUPPORTED: [&str; 4] = ["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];

const PARSE_ERROR: i64 = -32700;
const INVALID_REQUEST: i64 = -32600;
const METHOD_NOT_FOUND: i64 = -32601;
const INVALID_PARAMS: i64 = -32602;
const NOT_INITIALIZED: i64 = -32002;

const INSTRUCTIONS: &str = "Tools for a folder of drone flights. Start with list_flights, then index_flight (builds the shot table), find_shots and see (contact sheet picture) to look at the footage, grab_still for one frame, pick_shots for a shot list, render_cut for a video, share_set for a public-safe picture set. Anything that renders, shares or sends a picture to a paid model needs confirm: true; without it the tool only says what it would do. Flights are named like 2026-11-28/Flight-1_1541 (or just Flight-1_1541).";

/// Where protocol messages go. Shared so a long-running tool can send
/// progress notifications from a helper thread.
pub type Out = Arc<Mutex<Box<dyn Write + Send>>>;

/// Write one message as one line and flush it.
pub fn send(out: &Out, msg: &Value) {
    let Ok(mut line) = serde_json::to_string(msg) else {
        return;
    };
    line.push('\n');
    if let Ok(mut w) = out.lock() {
        let _ = w.write_all(line.as_bytes());
        let _ = w.flush();
    }
}

/// Progress reporting for one tools/call. Sends `notifications/progress` only
/// when the client gave a `progressToken` in `_meta`.
pub struct Progress {
    token: Option<Value>,
    out: Out,
    counter: AtomicU64,
}

/// How often a long-running tool says it is still working.
const HEARTBEAT: Duration = Duration::from_secs(3);

impl Progress {
    pub fn new(token: Option<Value>, out: Out) -> Progress {
        Progress {
            token,
            out,
            counter: AtomicU64::new(0),
        }
    }

    /// One progress notification (the number only ever goes up, as the spec requires).
    pub fn note(&self, message: &str) {
        if let Some(t) = &self.token {
            let n = self.counter.fetch_add(1, Ordering::SeqCst) + 1;
            send(
                &self.out,
                &json!({"jsonrpc": "2.0", "method": "notifications/progress", "params": {"progressToken": t, "progress": n, "message": message}}),
            );
        }
    }

    /// Run `f`, saying "started", then "still working" every few seconds, then "done".
    pub fn working<T>(&self, label: &str, f: impl FnOnce() -> T) -> T {
        if self.token.is_none() {
            return f();
        }
        self.note(&format!("{label}: started"));
        let done = AtomicBool::new(false);
        let started = std::time::Instant::now();
        let r = std::thread::scope(|s| {
            s.spawn(|| {
                let mut waited = Duration::ZERO;
                while !done.load(Ordering::SeqCst) {
                    std::thread::sleep(Duration::from_millis(100));
                    waited += Duration::from_millis(100);
                    if waited >= HEARTBEAT && !done.load(Ordering::SeqCst) {
                        waited = Duration::ZERO;
                        self.note(&format!(
                            "{label}: still working ({} s)",
                            started.elapsed().as_secs()
                        ));
                    }
                }
            });
            let r = f();
            done.store(true, Ordering::SeqCst);
            r
        });
        self.note(&format!("{label}: done"));
        r
    }
}

fn error_reply(id: Value, code: i64, message: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
}

fn result_reply(id: Value, result: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "result": result})
}

/// The server's state across one connection.
pub struct Server {
    ctx: Ctx,
    out: Out,
    initialized: bool,
}

impl Server {
    pub fn new(ctx: Ctx, out: Out) -> Server {
        Server {
            ctx,
            out,
            initialized: false,
        }
    }

    /// Handle one line. Returns the reply to send, if any (notifications and
    /// replies from the client get none).
    pub fn handle_line(&mut self, line: &str) -> Option<Value> {
        let v: Value = match serde_json::from_str(line) {
            Ok(v) => v,
            Err(e) => {
                return Some(error_reply(
                    Value::Null,
                    PARSE_ERROR,
                    &format!("Parse error: {e}"),
                ));
            }
        };
        let Some(obj) = v.as_object() else {
            let msg = if v.is_array() {
                "Invalid Request: batches are not supported; send one message per line"
            } else {
                "Invalid Request: a message must be a JSON object"
            };
            return Some(error_reply(Value::Null, INVALID_REQUEST, msg));
        };
        let id = obj.get("id").cloned();
        let id_ok = matches!(id, None | Some(Value::String(_)) | Some(Value::Number(_)));
        if !id_ok {
            return Some(error_reply(
                Value::Null,
                INVALID_REQUEST,
                "Invalid Request: id must be a string or a number",
            ));
        }
        if obj.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
            return Some(error_reply(
                id.unwrap_or(Value::Null),
                INVALID_REQUEST,
                "Invalid Request: jsonrpc must be \"2.0\"",
            ));
        }
        let Some(method) = obj.get("method").and_then(Value::as_str) else {
            // A response to something we sent (we send no requests); ignore it.
            if id.is_some() && (obj.contains_key("result") || obj.contains_key("error")) {
                return None;
            }
            return Some(error_reply(
                id.unwrap_or(Value::Null),
                INVALID_REQUEST,
                "Invalid Request: no method",
            ));
        };
        let params = obj.get("params").cloned().unwrap_or(Value::Null);
        let Some(id) = id else {
            // A notification: act on the one that matters, ignore the rest.
            if method == "notifications/initialized" {
                self.initialized = true;
            }
            return None;
        };
        Some(match self.dispatch(method, &params) {
            Ok(r) => result_reply(id, r),
            Err((code, msg)) => error_reply(id, code, &msg),
        })
    }

    fn dispatch(
        &mut self,
        method: &str,
        params: &Value,
    ) -> std::result::Result<Value, (i64, String)> {
        match method {
            "ping" => Ok(json!({})),
            "initialize" => self.initialize(params),
            _ if !self.initialized => Err((
                NOT_INITIALIZED,
                "Server not initialized: send initialize first".into(),
            )),
            "tools/list" => Ok(json!({"tools": tools::definitions()})),
            "tools/call" => self.call(params),
            _ => Err((METHOD_NOT_FOUND, format!("Method not found: {method}"))),
        }
    }

    fn initialize(&mut self, params: &Value) -> std::result::Result<Value, (i64, String)> {
        let Some(asked) = params.get("protocolVersion").and_then(Value::as_str) else {
            return Err((
                INVALID_PARAMS,
                "Invalid params: protocolVersion (a string) is required".into(),
            ));
        };
        let version = if SUPPORTED.contains(&asked) {
            asked
        } else {
            LATEST
        };
        // Some clients skip the `initialized` notification; be forgiving and
        // serve once initialize has been answered.
        self.initialized = true;
        Ok(json!({
            "protocolVersion": version,
            "capabilities": {"tools": {"listChanged": false}},
            "serverInfo": {"name": "dji-offload", "title": "DJI Offload", "version": env!("CARGO_PKG_VERSION")},
            "instructions": INSTRUCTIONS,
        }))
    }

    fn call(&mut self, params: &Value) -> std::result::Result<Value, (i64, String)> {
        let Some(name) = params.get("name").and_then(Value::as_str) else {
            return Err((
                INVALID_PARAMS,
                "Invalid params: name (a string) is required".into(),
            ));
        };
        let args = match params.get("arguments") {
            None | Some(Value::Null) => json!({}),
            Some(a) if a.is_object() => a.clone(),
            Some(_) => {
                return Err((
                    INVALID_PARAMS,
                    "Invalid params: arguments must be an object".into(),
                ));
            }
        };
        let Some(tool) = tools::find(name) else {
            return Err((INVALID_PARAMS, format!("Unknown tool: {name}")));
        };
        let token = params
            .pointer("/_meta/progressToken")
            .filter(|t| t.is_string() || t.is_number())
            .cloned();
        let progress = Progress::new(token, self.out.clone());
        // Problems with the arguments or with the work itself are tool
        // errors (isError), so the model can read them and try again.
        let outcome = tools::validate_args(&tool.schema(), &args)
            .map_err(anyhow::Error::msg)
            .and_then(|()| (tool.run)(&self.ctx, &args, &progress));
        Ok(match outcome {
            Ok(content) => json!({"content": content, "isError": false}),
            Err(e) => {
                json!({"content": [{"type": "text", "text": format!("{e:#}")}], "isError": true})
            }
        })
    }
}

/// Serve until the input ends. Lines are read as bytes so a bad byte is a
/// parse error, not the end of the connection.
pub fn serve(ctx: Ctx, mut input: impl BufRead, out: Out) -> io::Result<()> {
    let mut server = Server::new(ctx, out.clone());
    let mut buf = Vec::new();
    loop {
        buf.clear();
        if input.read_until(b'\n', &mut buf)? == 0 {
            return Ok(());
        }
        let line = String::from_utf8_lossy(&buf);
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(reply) = server.handle_line(line) {
            send(&out, &reply);
        }
    }
}

// ---------- the command ----------

fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// Ready-to-paste setup text for the installed binary.
pub fn config_text(exe: &str, roots: &[PathBuf]) -> String {
    let mut args = vec![json!("mcp")];
    let mut cmd = format!("claude mcp add dji-offload -- {} mcp", shell_quote(exe));
    for r in roots {
        args.push(json!("--root"));
        args.push(json!(r.display().to_string()));
        cmd += &format!(" --root {}", shell_quote(&r.display().to_string()));
    }
    let snippet = json!({"mcpServers": {"dji-offload": {"command": exe, "args": args}}});
    format!(
        "Claude Desktop: add this to claude_desktop_config.json\n(macOS: ~/Library/Application Support/Claude/claude_desktop_config.json), merging it with any mcpServers already there, then quit and reopen Claude Desktop:\n\n{}\n\nClaude Code: run this once\n\n{cmd}\n\nThen ask Claude about your latest flight. Details: dji-offload how mcp\n",
        serde_json::to_string_pretty(&snippet).unwrap_or_default()
    )
}

/// `dji-offload mcp [--print-config] [--root DIR]...`
pub fn run_cmd(print_config: bool, roots: Vec<PathBuf>) -> Result<()> {
    if print_config {
        let exe = std::env::current_exe()?;
        print!("{}", config_text(&exe.display().to_string(), &roots));
        return Ok(());
    }
    for r in &roots {
        if !r.is_dir() {
            bail!("--root {} is not a folder", r.display());
        }
    }
    let ctx = Ctx {
        cfg: None,
        extra_roots: roots,
    };
    let stdin = io::stdin();
    let out: Out = Arc::new(Mutex::new(Box::new(io::stdout())));
    eprintln!(
        "dji-offload MCP server {} ready on stdio (protocol {LATEST})",
        env!("CARGO_PKG_VERSION")
    );
    serve(ctx, stdin.lock(), out)?;
    Ok(())
}

#[cfg(test)]
mod tests;
