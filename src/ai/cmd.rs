//! The `ai` commands and `set anthropic-key`.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::budget::{self, Usage};
use super::client::{Block, Client, Req, parse_message, prepare_image};
use super::key;
use super::pick::{self, PicksFile};
use crate::config::{Config, state_dir};
use crate::shots::ShotIndex;

/// Output tokens assumed when estimating (the worst case is `MAX_TOKENS`).
const EXPECTED_OUT: u64 = 1500;

pub fn taste_path(home: &Path) -> PathBuf {
    home.join("taste.md")
}

// ---------- key ----------

pub fn set_key(remove: bool) -> Result<String> {
    if remove {
        let had = key::keychain_remove()?;
        return Ok(if had {
            "Anthropic API key removed from the Keychain".into()
        } else {
            "No Anthropic API key was in the Keychain".into()
        });
    }
    let k = key::read_secret()?;
    if k.is_empty() {
        bail!("no key was entered");
    }
    key::keychain_set(&k)?;
    Ok(
        "Anthropic API key saved in the macOS Keychain. Check it with `dji-offload ai status`."
            .into(),
    )
}

// ---------- status ----------

pub fn status_text(cfg: &Config, home: &Path) -> String {
    let found = key::find();
    let (spent, calls) = budget::month_spend(home, &budget::month_now());
    let on = super::enabled(cfg, found.is_some());
    let mut t = String::new();
    t += &format!(
        "AI helper:      {} (setting: {})\n",
        if on { "on" } else { "off" },
        cfg.ai
    );
    t += &match &found {
        Some((_, s)) => format!("API key:        yes, from {}\n", s.label()),
        None => "API key:        no (dji-offload set anthropic-key). Without a key the heuristic picker is used.\n".into(),
    };
    t += &format!("Fast model:     {}\n", cfg.ai_model_fast);
    t += &format!("Smart model:    {}\n", cfg.ai_model_smart);
    t += &format!(
        "This month:     about ${spent:.2} of ${:.2} budget ({calls} calls; estimated from token counts)\n",
        cfg.ai_monthly_budget
    );
    t += &format!("Per-run limit:  ${:.2}\n", cfg.ai_per_run_budget);
    t += &format!("Usage log:      {}\n", budget::csv_path(home).display());
    t
}

// ---------- the request ----------

pub struct PickJob<'a> {
    pub flight: &'a Path,
    pub idx: &'a ShotIndex,
    /// Overview first, then the clip sheets: (label, image file).
    pub sheets: Vec<(String, PathBuf)>,
    pub cfg: &'a Config,
    pub home: &'a Path,
    pub taste: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
struct Pending {
    batch_id: String,
    model: String,
    created: String,
    est_cost_usd: f64,
}

fn pending_path(flight: &Path) -> PathBuf {
    flight.join(".dji-offload").join("ai-batch.json")
}

fn estimate(req: &Req, batch: bool) -> (f64, f64) {
    let input = req.estimate_input_tokens();
    let exp = budget::cost(
        &req.model,
        &Usage {
            input,
            output: EXPECTED_OUT,
            ..Default::default()
        },
        batch,
    );
    let worst = budget::cost(
        &req.model,
        &Usage {
            input,
            output: req.max_tokens as u64,
            ..Default::default()
        },
        batch,
    );
    (exp, worst)
}

fn build_request(job: &PickJob, model: &str) -> Result<Req> {
    let mut sheets = Vec::new();
    for (label, p) in &job.sheets {
        sheets.push((label.clone(), prepare_image(p)?));
    }
    Ok(pick::request(model, job.idx, sheets, job.taste.as_deref()))
}

/// Ask the model for picks. `dry_run` prints size and cost and sends nothing.
/// With `batch`, submits to the Batch API and returns None (collect later).
pub fn pick_ai(
    job: &PickJob,
    client: &Client,
    model: &str,
    dry_run: bool,
    batch: bool,
    say: &dyn Fn(&str),
) -> Result<Option<(PathBuf, PicksFile)>> {
    let req = build_request(job, model)?;
    let (exp, worst) = estimate(&req, batch);
    let imgs = req
        .blocks
        .iter()
        .filter(|b| matches!(b, Block::Image { .. }))
        .count();
    say(&format!(
        "Request to {model}: {imgs} pictures ({} KB), about {} input tokens, estimated ${exp:.3} (at most ${worst:.2}){}",
        req.image_bytes() / 1024,
        req.estimate_input_tokens(),
        if batch { ", batch price" } else { "" }
    ));
    if dry_run {
        say("Dry run: nothing was sent.");
        return Ok(None);
    }
    budget::guard(
        job.home,
        &budget::month_now(),
        worst,
        job.cfg.ai_monthly_budget,
        job.cfg.ai_per_run_budget,
    )?;
    if batch {
        let body = json!({"requests": [{"custom_id": "pick", "params": req.body()}]});
        let v = client.post_json("/v1/messages/batches", &body)?;
        let id = v
            .get("id")
            .and_then(|i| i.as_str())
            .context("the API did not return a batch id")?;
        let p = Pending {
            batch_id: id.into(),
            model: model.into(),
            created: chrono::Local::now().to_rfc3339(),
            est_cost_usd: exp,
        };
        std::fs::create_dir_all(job.flight.join(".dji-offload"))?;
        crate::imaging::write_atomic(&pending_path(job.flight), &serde_json::to_vec_pretty(&p)?)?;
        say(&format!(
            "Batch submitted ({id}). Most finish within an hour. Then: dji-offload ai batch-collect {}",
            job.flight.display()
        ));
        return Ok(None);
    }
    let reply = client.send(&req)?;
    let cost = budget::log(job.home, model, "pick", &reply.usage, false)?;
    let Some(json) = reply.json else {
        if reply.stop_reason == "max_tokens" {
            bail!("the answer was cut off (too long)");
        }
        bail!("the model answered in text instead of the structured form");
    };
    let (file, warn) = pick::validate(
        &json,
        job.idx,
        &pick::flight_name(job.flight),
        &format!("ai:{model}"),
    )?;
    for w in warn {
        say(&format!("note: {w}"));
    }
    let path = pick::write(job.flight, &file)?;
    say(&format!(
        "Used {} input and {} output tokens, about ${cost:.3}.",
        reply.usage.prompt_tokens(),
        reply.usage.output
    ));
    Ok(Some((path, file)))
}

pub fn batch_status(flight: &Path, client: &Client, say: &dyn Fn(&str)) -> Result<()> {
    let p: Pending = serde_json::from_slice(
        &std::fs::read(pending_path(flight)).context("no batch is pending for this flight")?,
    )?;
    let v = client.get_json(&format!("/v1/messages/batches/{}", p.batch_id))?;
    let st = v
        .get("processing_status")
        .and_then(|s| s.as_str())
        .unwrap_or("unknown");
    let c = |k: &str| {
        v.pointer(&format!("/request_counts/{k}"))
            .and_then(|x| x.as_u64())
            .unwrap_or(0)
    };
    say(&format!(
        "Batch {}: {st} ({} working, {} done, {} failed)",
        p.batch_id,
        c("processing"),
        c("succeeded"),
        c("errored") + c("expired") + c("canceled")
    ));
    Ok(())
}

/// Fetch a finished batch, write picks.json. Returns false if not ready.
pub fn batch_collect(
    flight: &Path,
    idx: &ShotIndex,
    home: &Path,
    client: &Client,
    say: &dyn Fn(&str),
) -> Result<bool> {
    let p: Pending = serde_json::from_slice(
        &std::fs::read(pending_path(flight)).context("no batch is pending for this flight")?,
    )?;
    let v = client.get_json(&format!("/v1/messages/batches/{}", p.batch_id))?;
    if v.get("processing_status").and_then(|s| s.as_str()) != Some("ended") {
        say("The batch is not finished yet. Try again later.");
        return Ok(false);
    }
    let text = client.get_text(&format!("/v1/messages/batches/{}/results", p.batch_id))?;
    let line = text
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .find(|l| l.get("custom_id").and_then(|c| c.as_str()) == Some("pick"));
    let Some(line) = line else {
        bail!("the batch has no result for this flight")
    };
    let ty = line
        .pointer("/result/type")
        .and_then(|t| t.as_str())
        .unwrap_or("");
    if ty != "succeeded" {
        let _ = std::fs::remove_file(pending_path(flight));
        bail!(
            "the batch request {ty} (nothing was billed); run `dji-offload ai pick` again or use --heuristic"
        );
    }
    let reply = parse_message(line.pointer("/result/message").unwrap_or(&Value::Null))?;
    let cost = budget::log(home, &p.model, "pick", &reply.usage, true)?;
    let json = reply
        .json
        .context("the model answered in text instead of the structured form")?;
    let (file, warn) = pick::validate(
        &json,
        idx,
        &pick::flight_name(flight),
        &format!("ai:{}", p.model),
    )?;
    for w in warn {
        say(&format!("note: {w}"));
    }
    let path = pick::write(flight, &file)?;
    let _ = std::fs::remove_file(pending_path(flight));
    say(&format!(
        "Wrote {} (batch price, about ${cost:.3}).",
        path.display()
    ));
    Ok(true)
}

const ASK_SYSTEM: &str = "You look at contact sheets of drone video for a small aerial photography company and answer the editor's question. Each sheet is a grid of frames with small labels (time, height in feet, speed in mph, camera heading, gimbal tilt, sharpness, camera move) over strips of speed, tilt and jitter. Answer only from what you can see and from those numbers. Say which clip and time (or frame number) you mean. If the pictures do not show enough to answer, say so. Be brief and plain. Never name the drone maker or model.";

/// Send sheets with a question; returns the answer.
pub fn ask(
    cfg: &Config,
    home: &Path,
    client: &Client,
    model: &str,
    sheets: &[(String, PathBuf)],
    question: &str,
    say: &dyn Fn(&str),
) -> Result<String> {
    let mut blocks = Vec::new();
    for (label, p) in sheets {
        blocks.push(Block::Text(label.clone()));
        blocks.push(prepare_image(p)?);
    }
    blocks.push(Block::Text(format!("Question: {question}")));
    let req = Req {
        model: model.into(),
        max_tokens: 1500,
        system: ASK_SYSTEM.into(),
        blocks,
        tool: None,
    };
    let (exp, worst) = estimate(&req, false);
    say(&format!(
        "Asking {model} about {} picture(s), estimated ${exp:.3}.",
        sheets.len()
    ));
    budget::guard(
        home,
        &budget::month_now(),
        worst,
        cfg.ai_monthly_budget,
        cfg.ai_per_run_budget,
    )?;
    let reply = client.send(&req)?;
    budget::log(home, model, "ask", &reply.usage, false)?;
    if reply.text.trim().is_empty() {
        bail!("the model sent no answer");
    }
    Ok(reply.text.trim().to_string())
}

// ---------- glue to the real flight folder (uses main.rs's ShotEnv) ----------

pub(crate) fn client_if_enabled(cfg: &Config) -> Result<Client, String> {
    let found = key::find();
    if !super::enabled(cfg, found.is_some()) {
        return Err(if cfg.ai == "off" {
            "the AI helper is off (dji-offload set ai on)".into()
        } else {
            "no API key (dji-offload set anthropic-key)".into()
        });
    }
    match found {
        Some((k, _)) => Ok(Client::new(&k)),
        None => Err("no API key (dji-offload set anthropic-key)".into()),
    }
}

pub(crate) fn load_or_build_index(env: &crate::ShotEnv) -> Result<ShotIndex> {
    let clips = crate::grab::find_clips(&env.dir);
    if clips.is_empty() {
        bail!("no video clips in {}", env.dir.display());
    }
    if let Some(i) = ShotIndex::load(&env.dir).filter(|i| i.is_current(&clips)) {
        return Ok(i);
    }
    eprintln!("Indexing the shots of {} first…", env.dir.display());
    env.notes();
    let aim = env.aim();
    let i = crate::shots::index_flight(&env.dir, &env.opts(aim.as_ref(), false), &|n| {
        eprintln!("  {n}")
    });
    i.save(&env.dir)?;
    Ok(i)
}

pub(crate) fn sheet_labels(written: &[PathBuf]) -> Vec<(String, PathBuf)> {
    written
        .iter()
        .take(pick::MAX_SHEETS + 1)
        .map(|p| {
            let n = p
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            let name = n
                .trim_end_matches(".see.jpg")
                .trim_end_matches(".jpg")
                .to_string();
            if n == "flight.see.jpg" {
                (
                    "Flight overview (one row per clip, 8 frames each, shots underneath):"
                        .to_string(),
                    p.clone(),
                )
            } else {
                (format!("Contact sheet for clip {name}:"), p.clone())
            }
        })
        .collect()
}

pub struct PickArgs {
    pub flight: PathBuf,
    pub model: Option<String>,
    pub dry_run: bool,
    pub heuristic: bool,
    pub batch: bool,
}

fn heuristic_pick(flight: &Path, idx: &ShotIndex) -> Result<()> {
    let f = pick::heuristic_for_secs(idx, &pick::flight_name(flight), crate::ai::pick::FILL_SECS);
    let path = pick::write(flight, &f)?;
    println!("{}", path.display());
    eprintln!(
        "Picked {} shots and {} stills by score (heuristic, no AI).",
        f.picks.len(),
        f.stills.len()
    );
    Ok(())
}

pub fn run_pick(a: &PickArgs) -> Result<()> {
    let cfg = Config::load()?;
    let home = state_dir()?;
    let env = crate::ShotEnv::new(&cfg, &a.flight)?;
    let idx = load_or_build_index(&env)?;
    if a.heuristic {
        return heuristic_pick(&env.dir, &idx);
    }
    let fallback = |why: &str| -> Result<()> {
        eprintln!("Not using AI: {why}. Falling back to the heuristic picker.");
        heuristic_pick(&env.dir, &idx)
    };
    let client = match client_if_enabled(&cfg) {
        Ok(c) => c,
        Err(why) if a.dry_run => bail!("{why}"),
        Err(why) => return fallback(&why),
    };
    let model = super::resolve_model(&cfg, a.model.as_deref().unwrap_or("smart"));
    let aim = env.aim();
    let written = crate::see::run(
        &crate::see::Opts {
            target: env.dir.clone(),
            out: None,
            index: env.opts(aim.as_ref(), false),
        },
        &|l| eprintln!("{l}"),
    )?;
    let job = PickJob {
        flight: &env.dir,
        idx: &idx,
        sheets: sheet_labels(&written),
        cfg: &cfg,
        home: &home,
        taste: std::fs::read_to_string(taste_path(&home)).ok(),
    };
    match pick_ai(&job, &client, &model, a.dry_run, a.batch, &|l| {
        eprintln!("{l}")
    }) {
        Ok(Some((path, f))) => {
            println!("{}", path.display());
            eprintln!(
                "Picked {} shots and {} stills with {model}.",
                f.picks.len(),
                f.stills.len()
            );
            Ok(())
        }
        Ok(None) => Ok(()),
        Err(e) if a.dry_run => Err(e),
        Err(e) => fallback(&e.to_string()),
    }
}

pub fn run_batch_status(flight: &Path) -> Result<()> {
    let cfg = Config::load()?;
    let c = client_if_enabled(&cfg).map_err(|e| anyhow::anyhow!(e))?;
    batch_status(&pick_dir(flight)?, &c, &|l| println!("{l}"))
}

pub fn run_batch_collect(flight: &Path) -> Result<()> {
    let cfg = Config::load()?;
    let home = state_dir()?;
    let c = client_if_enabled(&cfg).map_err(|e| anyhow::anyhow!(e))?;
    let dir = pick_dir(flight)?;
    let idx = ShotIndex::load(&dir)
        .context("no shot index for this flight; run `dji-offload shots` first")?;
    if batch_collect(&dir, &idx, &home, &c, &|l| eprintln!("{l}"))? {
        println!("{}", pick::picks_path(&dir).display());
    }
    Ok(())
}

fn pick_dir(flight: &Path) -> Result<PathBuf> {
    let cfg = Config::load()?;
    Ok(crate::ShotEnv::new(&cfg, flight)?.dir)
}

pub fn run_status() -> Result<()> {
    print!("{}", status_text(&Config::load()?, &state_dir()?));
    Ok(())
}

/// `see … --ask`: send the pictures `see` just made with the question.
pub fn run_ask(written: &[PathBuf], question: &str, model: Option<&str>) -> Result<()> {
    let cfg = Config::load()?;
    let home = state_dir()?;
    let client = client_if_enabled(&cfg).map_err(|e| anyhow::anyhow!(e))?;
    let model = super::resolve_model(&cfg, model.unwrap_or("fast"));
    let sheets = sheet_labels(written);
    let answer = ask(&cfg, &home, &client, &model, &sheets, question, &|l| {
        eprintln!("{l}")
    })?;
    println!("{answer}");
    Ok(())
}
