use crate::{acp_client::AcpClient, storage};
use anyhow::{Context, Result, anyhow, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    env, fs,
    os::windows::process::CommandExt as _,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::{Child, ChildStdin, Command},
    sync::{Mutex as AsyncMutex, mpsc},
};

pub const OPENCODE: &str = "OpenCode";
pub const ANTIGRAVITY: &str = "Antigravity";
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const FRESH_AFTER_MS: u64 = 12 * 60 * 60 * 1000;
const CATALOG_TTL_MS: u64 = 24 * 60 * 60 * 1000;

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn local_dir() -> Result<PathBuf> {
    Ok(PathBuf::from(env::var_os("LOCALAPPDATA").context("Missing LocalAppData")?).join("Relay"))
}

fn env_path(name: &str) -> Option<PathBuf> {
    env::var_os(name)
        .map(PathBuf::from)
        .filter(|p| p.is_file())
}

#[derive(Clone)]
pub struct CliProgram {
    pub program: PathBuf,
    pub prefix: Vec<String>,
    pub path: PathBuf,
}

impl CliProgram {
    fn from_path(path: PathBuf) -> Self {
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if ext == "cmd" || ext == "bat" {
            let comspec = env::var_os("COMSPEC")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("cmd.exe"));
            Self {
                program: comspec,
                prefix: vec![
                    "/D".into(),
                    "/C".into(),
                    path.to_string_lossy().into_owned(),
                ],
                path,
            }
        } else {
            Self {
                program: path.clone(),
                prefix: Vec::new(),
                path,
            }
        }
    }
    fn command(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(&self.program);
        cmd.args(&self.prefix).args(args);
        cmd
    }
}

fn first_file(candidates: impl IntoIterator<Item = PathBuf>) -> Option<PathBuf> {
    candidates.into_iter().find(|p| p.is_file())
}

fn path_dirs() -> Vec<PathBuf> {
    env::var_os("PATH")
        .map(|p| env::split_paths(&p).collect())
        .unwrap_or_default()
}

pub fn opencode_program() -> Option<CliProgram> {
    let appdata = env::var_os("APPDATA").map(PathBuf::from);
    let local = env::var_os("LOCALAPPDATA").map(PathBuf::from);
    let home = env::var_os("USERPROFILE").map(PathBuf::from);
    let mut candidates = Vec::new();
    if let Some(p) = env_path("RELAY_OPENCODE_BIN") {
        candidates.push(p);
    }
    if let Some(dir) = appdata.as_ref() {
        candidates.push(
            dir.join("npm/node_modules/@opencode/cli/bin/opencode.exe"),
        );
        candidates.push(dir.join("npm/node_modules/opencode-ai/bin/opencode.exe"));
        candidates.push(dir.join("npm/node_modules/@opencode/cli/bin/opencode"));
        candidates.push(dir.join("npm/opencode.cmd"));
    }
    if let Some(dir) = local.as_ref() {
        candidates.push(dir.join("Programs/opencode/opencode.exe"));
        candidates.push(dir.join("opencode/bin/opencode.exe"));
    }
    if let Some(dir) = home.as_ref() {
        candidates.push(dir.join(".opencode/bin/opencode.exe"));
        candidates.push(dir.join(".bun/bin/opencode.exe"));
    }
    for dir in path_dirs() {
        candidates.push(dir.join("opencode.exe"));
    }
    if let Some(path) = first_file(candidates) {
        return Some(CliProgram::from_path(path));
    }
    // Some global npm layouts keep the real executable below the shim directory.
    for dir in path_dirs() {
        for rel in [
            "node_modules/@opencode/cli/bin/opencode.exe",
            "node_modules/opencode-ai/bin/opencode.exe",
        ] {
            let p = dir.join(rel);
            if p.is_file() {
                return Some(CliProgram::from_path(p));
            }
        }
    }
    None
}

pub fn agy_program() -> Option<CliProgram> {
    let local = env::var_os("LOCALAPPDATA").map(PathBuf::from);
    let home = env::var_os("USERPROFILE").map(PathBuf::from);
    let mut candidates = Vec::new();
    if let Some(p) = env_path("RELAY_AGY_BIN") {
        candidates.push(p);
    }
    if let Some(dir) = home.as_ref() {
        candidates.push(dir.join(".gemini/bin/agy.exe"));
    }
    if let Some(dir) = local.as_ref() {
        candidates.push(dir.join("agy/bin/agy.exe"));
        candidates.push(dir.join("Programs/Antigravity/agy.exe"));
    }
    for dir in path_dirs() {
        candidates.push(dir.join("agy.exe"));
        candidates.push(dir.join("antigravity.exe"));
    }
    if let Some(dir) = local.as_ref() {
        candidates.push(dir.join("agy/bin/antigravity.exe"));
    }
    first_file(candidates).map(CliProgram::from_path)
}

pub fn cli_program(provider: &str) -> Result<CliProgram> {
    match provider {
        OPENCODE => opencode_program().ok_or_else(|| {
            anyhow!(
                "OpenCode CLI not found. Install OpenCode, sign in with `opencode auth login`, then reopen Relay."
            )
        }),
        ANTIGRAVITY => agy_program().ok_or_else(|| {
            anyhow!(
                "Antigravity CLI (agy) not found. Install Antigravity CLI (`agy`) and sign in, then reopen Relay."
            )
        }),
        _ => bail!("Not a CLI provider"),
    }
}

struct CommandOutput {
    success: bool,
    stdout: String,
    stderr: String,
}

impl CommandOutput {
    fn text(&self) -> String {
        let mut text = self.stderr.trim().to_string();
        if !self.stdout.trim().is_empty() {
            if !text.is_empty() {
                text.push('\n');
            }
            text.push_str(self.stdout.trim());
        }
        text
    }
    fn short_error(&self) -> String {
        let text = self.text();
        let clipped: String = text.chars().take(600).collect();
        if clipped.trim().is_empty() {
            "Command failed with no output".into()
        } else {
            clipped
        }
    }
}

async fn run_cli(program: &CliProgram, args: &[&str], timeout: Duration) -> Result<CommandOutput> {
    let mut cmd = program.command(args);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .creation_flags(CREATE_NO_WINDOW);
    let out = tokio::time::timeout(timeout, cmd.output())
        .await
        .map_err(|_| anyhow!("Timed out running {}", program.path.display()))?
        .with_context(|| format!("Could not run {}", program.path.display()))?;
    Ok(CommandOutput {
        success: out.status.success(),
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
    })
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CredentialInfo {
    pub label: String,
    pub active: bool,
}

pub fn parse_credentials(v: &Value) -> Vec<CredentialInfo> {
    let mut out = Vec::new();
    let Some(items) = v["data"].as_array() else {
        return out;
    };
    for item in items {
        let integration = item["integrationID"].as_str().unwrap_or("opencode");
        if !integration.eq_ignore_ascii_case("opencode") {
            continue;
        }
        let Some(label) = item["label"].as_str().map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        if out.iter().any(|c: &CredentialInfo| c.label == label) {
            continue;
        }
        out.push(CredentialInfo {
            label: label.to_string(),
            active: item["active"].as_bool().unwrap_or(false),
        });
    }
    out
}

async fn opencode_credentials(cli: &CliProgram) -> Result<Vec<CredentialInfo>> {
    let out = run_cli(
        cli,
        &["api", "GET", "/api/credential"],
        Duration::from_secs(25),
    )
    .await?;
    if !out.success {
        // Never include stdout here: the credential response contains tokens.
        let detail = out.stderr.trim();
        let detail: String = detail.chars().take(300).collect();
        bail!(
            "Could not read OpenCode accounts. {}",
            if detail.is_empty() {
                "OpenCode credential command failed."
            } else {
                &detail
            }
        );
    }
    let text = out.stdout.trim();
    let start = text.find('{').unwrap_or(0);
    let v: Value = serde_json::from_str(&text[start..])
        .context("OpenCode returned an unexpected credential response.")?;
    let creds = parse_credentials(&v);
    Ok(creds)
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct OpenCodeState {
    #[serde(default)]
    pub last_exhausted: Option<String>,
    #[serde(default)]
    pub routes: BTreeMap<String, u64>,
    #[serde(default)]
    pub updated_at: u64,
}

fn opencode_state_path() -> Result<PathBuf> {
    Ok(local_dir()?.join("opencode-accounts.json"))
}

static OC_STATE_LOCK: Mutex<()> = Mutex::new(());

pub fn load_opencode_state() -> OpenCodeState {
    let Ok(path) = opencode_state_path() else {
        return OpenCodeState::default();
    };
    fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

pub fn save_opencode_state(state: &OpenCodeState) -> Result<()> {
    let _guard = OC_STATE_LOCK.lock().unwrap();
    save_opencode_state_unlocked(state)
}

fn save_opencode_state_unlocked(state: &OpenCodeState) -> Result<()> {
    let path = opencode_state_path()?;
    fs::create_dir_all(path.parent().unwrap())?;
    storage::atomic(&path, &serde_json::to_vec_pretty(state)?)
}

pub fn prune_opencode_state(state: &mut OpenCodeState, now: u64) -> bool {
    let before = state.routes.len();
    state
        .routes
        .retain(|_, t| now.saturating_sub(*t) < FRESH_AFTER_MS);
    let mut changed = before != state.routes.len();
    if let Some(last) = state.last_exhausted.clone() {
        if !state.routes.contains_key(&last) {
            state.last_exhausted = state
                .routes
                .iter()
                .max_by_key(|(_, t)| **t)
                .map(|(l, _)| l.clone());
            changed = true;
        }
    }
    changed
}

pub fn mark_opencode_exhausted(state: &mut OpenCodeState, label: &str, now: u64) {
    prune_opencode_state(state, now);
    state.routes.insert(label.to_string(), now);
    state.last_exhausted = Some(label.to_string());
    state.updated_at = now;
}

pub fn clear_opencode_exhausted(state: &mut OpenCodeState, label: &str, now: u64) {
    let removed = state.routes.remove(label).is_some();
    if state.last_exhausted.as_deref() == Some(label) {
        state.last_exhausted = state
            .routes
            .iter()
            .max_by_key(|(_, t)| **t)
            .map(|(l, _)| l.clone());
    }
    if removed || state.updated_at == 0 {
        state.updated_at = now;
    }
}

/// Pick the account that should run the next OpenCode turn.
///
/// The currently active account is kept while it has no unexpired exhaustion
/// record. Otherwise the freshest remaining account wins: accounts that never
/// ran out come first, then accounts whose exhaustion record is oldest, while
/// the most recently exhausted account is avoided.
pub fn choose_opencode_account(
    accounts: &[String],
    active: Option<&str>,
    state: &OpenCodeState,
    now: u64,
) -> Option<String> {
    if accounts.is_empty() {
        return None;
    }
    let exhausted = |label: &str| {
        state
            .routes
            .get(label)
            .is_some_and(|t| now.saturating_sub(*t) < FRESH_AFTER_MS)
    };
    if let Some(current) = active.filter(|a| accounts.iter().any(|x| x == a)) {
        if !exhausted(current) {
            return Some(current.to_string());
        }
    }
    let last = state.last_exhausted.as_deref();
    let mut candidates: Vec<(u64, usize, &String)> = accounts
        .iter()
        .enumerate()
        .filter(|(_, label)| !exhausted(label))
        .map(|(i, label)| {
            let stamp = state.routes.get(label).copied().unwrap_or(0);
            let penalty = if Some(label.as_str()) == last && stamp > 0 {
                1u8
            } else {
                0u8
            };
            (stamp, i, label, penalty)
        })
        .map(|(stamp, i, label, penalty)| {
            // Keep the penalty in the low bits only when both accounts have
            // never been exhausted; stamp 0 sorts first in either case.
            (stamp * 2 + penalty as u64, i, label)
        })
        .collect();
    candidates.sort_by_key(|(key, i, _)| (*key, *i));
    candidates
        .first()
        .map(|(_, _, label)| (*label).clone())
}

fn parse_usage_limits(text: &str) -> Result<Value> {
    let trimmed = text.trim();
    let start = trimmed
        .find('{')
        .ok_or_else(|| anyhow!("OpenCode usage response was not JSON"))?;
    let end = trimmed.rfind('}').map(|i| i + 1).unwrap_or(trimmed.len());
    serde_json::from_str(&trimmed[start..end])
        .with_context(|| "Could not parse OpenCode usage limits")
}

async fn opencode_usage_limits(cli: &CliProgram) -> Result<Value> {
    let out = run_cli(
        cli,
        &["api", "GET", "/api/experimental/usage/limits"],
        Duration::from_secs(25),
    )
    .await?;
    if !out.success {
        bail!("Could not read OpenCode usage limits. {}", out.short_error());
    }
    parse_usage_limits(&out.stdout)
}

fn json_number_at(v: &Value, keys: &[&str]) -> Option<f64> {
    let map = v.as_object()?;
    for (k, val) in map {
        let key = k.to_ascii_lowercase();
        if keys.contains(&key.as_str()) {
            if let Some(n) = val.as_f64() {
                return Some(n);
            }
            if let Some(s) = val.as_str() {
                let cleaned = s.trim().trim_end_matches('%');
                if let Ok(n) = cleaned.parse::<f64>() {
                    return Some(n);
                }
            }
        }
    }
    None
}

/// Detect a zero/exhausted quota in an OpenCode usage-limits payload.
pub fn usage_is_exhausted(v: &Value) -> bool {
    match v {
        Value::Object(map) => {
            let remaining = json_number_at(v, &[
                "remaining",
                "remaining_fraction",
                "remaining_percent",
                "remainingpercentage",
                "left",
                "balance",
                "available",
            ]);
            if remaining.is_some_and(|n| n <= 0.0) {
                return true;
            }
            for key in [
                "exhausted",
                "depleted",
                "limit_reached",
                "limitreached",
                "over_limit",
                "blocked",
            ] {
                let val = map
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case(key))
                    .map(|(_, v)| v);
                if val.and_then(Value::as_bool) == Some(true) {
                    return true;
                }
            }
            for key in ["status", "state"] {
                if let Some(s) = map
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case(key))
                    .and_then(|(_, v)| v.as_str())
                {
                    let s = s.to_ascii_lowercase();
                    if matches!(
                        s.as_str(),
                        "exhausted" | "depleted" | "limit_reached" | "exceeded" | "blocked" | "zero"
                    ) {
                        return true;
                    }
                }
            }
            let used = json_number_at(v, &["used", "spent", "consumed"]);
            let limit = json_number_at(v, &["limit", "total", "max", "budget"]);
            if let (Some(used), Some(limit)) = (used, limit) {
                if limit > 0.0 && used >= limit {
                    return true;
                }
            }
            let percent = json_number_at(v, &[
                "used_percent",
                "usedpercent",
                "percent_used",
                "usage_percent",
                "usagepercent",
            ]);
            if percent.is_some_and(|p| p >= 100.0) {
                return true;
            }
            map.values().any(usage_is_exhausted)
        }
        Value::Array(items) => items.iter().any(usage_is_exhausted),
        Value::String(s) => {
            let l = s.to_ascii_lowercase();
            l.contains("limit reached")
                || l.contains("usage limit")
                || l.contains("quota exceeded")
                || l.contains("out of credits")
                || l.contains("exhausted")
        }
        _ => false,
    }
}

/// True when a provider/tool error looks like an exhausted usage quota.
pub fn is_usage_limit_error(text: &str) -> bool {
    let t = text.to_ascii_lowercase();
    const NEEDLES: &[&str] = &[
        "usage limit",
        "usage_limit",
        "limit reached",
        "limit exceeded",
        "quota exceeded",
        "quota exhausted",
        "quota reached",
        "quota",
        "rate limit",
        "rate_limit",
        "too many requests",
        "free usage",
        "insufficient balance",
        "insufficient_quota",
        "insufficient credits",
        "insufficient_credits",
        "out of credits",
        "no credits",
        "credit balance",
        "credits exhausted",
        "billing",
        "payment required",
        "spending limit",
        "daily limit",
        "weekly limit",
        "monthly limit",
        "account limit",
        "http 429",
        "status 429",
        " 429",
        "http 402",
        "status 402",
        " 402",
    ];
    NEEDLES.iter().any(|n| t.contains(n))
}

static OC_ROUTE_LOCK: AsyncMutex<()> = AsyncMutex::const_new(());

fn update_opencode_state(f: impl FnOnce(&mut OpenCodeState)) -> OpenCodeState {
    let _guard = OC_STATE_LOCK.lock().unwrap();
    let mut state = load_opencode_state();
    f(&mut state);
    let _ = save_opencode_state_unlocked(&state);
    state
}

pub fn opencode_mark_success(label: &str) {
    let now = now_ms();
    update_opencode_state(|state| {
        if state.routes.contains_key(label) || state.last_exhausted.as_deref() == Some(label) {
            clear_opencode_exhausted(state, label, now);
        }
    });
}

pub fn opencode_mark_exhausted(label: &str) {
    let now = now_ms();
    update_opencode_state(|state| mark_opencode_exhausted(state, label, now));
}

pub fn opencode_reset_state() -> Result<()> {
    let _guard = OC_STATE_LOCK.lock().unwrap();
    save_opencode_state_unlocked(&OpenCodeState::default())
}

async fn opencode_switch_raw(cli: &CliProgram, label: &str) -> Result<()> {
    let out = run_cli(
        cli,
        &["auth", "switch", "OpenCode", label],
        Duration::from_secs(30),
    )
    .await?;
    if !out.success {
        bail!(
            "Could not switch OpenCode to {label}. {}",
            out.short_error()
        );
    }
    Ok(())
}

pub async fn opencode_switch_account(label: &str) -> Result<()> {
    let cli = cli_program(OPENCODE)?;
    let creds = opencode_credentials(&cli).await?;
    ensure!(
        creds.iter().any(|c| c.label == label),
        "OpenCode account {label} is not signed in"
    );
    let _guard = OC_ROUTE_LOCK.lock().await;
    opencode_switch_raw(&cli, label).await?;
    let creds = opencode_credentials(&cli).await?;
    ensure!(
        creds.iter().any(|c| c.active && c.label == label),
        "OpenCode did not switch to {label}"
    );
    let now = now_ms();
    update_opencode_state(|state| clear_opencode_exhausted(state, label, now));
    Ok(())
}

pub struct Route {
    pub account: String,
}

pub enum RouteResult {
    Ready(Route),
    AllExhausted,
}

/// Pick, switch to and verify a usable OpenCode account before a turn.
pub async fn opencode_prepare_route() -> Result<RouteResult> {
    let _route_guard = OC_ROUTE_LOCK.lock().await;
    let cli = cli_program(OPENCODE)?;
    let creds = opencode_credentials(&cli).await?;
    let labels: Vec<String> = creds.iter().map(|c| c.label.clone()).collect();
    if labels.is_empty() {
        bail!(
            "No OpenCode accounts found. Run `opencode auth login` in a terminal and sign in, then refresh Relay."
        );
    }
    let now = now_ms();
    let mut state = load_opencode_state();
    if prune_opencode_state(&mut state, now) {
        let _ = update_opencode_state(|s| {
            prune_opencode_state(s, now);
        });
    }
    let mut active = creds.iter().find(|c| c.active).map(|c| c.label.clone());
    for _ in 0..=labels.len() {
        let Some(chosen) = choose_opencode_account(&labels, active.as_deref(), &state, now) else {
            return Ok(RouteResult::AllExhausted);
        };
        if active.as_deref() != Some(chosen.as_str()) {
            opencode_switch_raw(&cli, &chosen).await?;
            active = Some(chosen.clone());
        }
        match opencode_usage_limits(&cli).await {
            Ok(usage) => {
                if usage_is_exhausted(&usage) {
                    mark_opencode_exhausted(&mut state, &chosen, now);
                    let _ = save_opencode_state(&state);
                    continue;
                }
                if state.routes.contains_key(&chosen)
                    || state.last_exhausted.as_deref() == Some(chosen.as_str())
                {
                    clear_opencode_exhausted(&mut state, &chosen, now);
                    let _ = save_opencode_state(&state);
                }
                return Ok(RouteResult::Ready(Route { account: chosen }));
            }
            Err(_) => {
                // Usage probing is best-effort; the prompt itself will reveal a limit.
                return Ok(RouteResult::Ready(Route { account: chosen }));
            }
        }
    }
    Ok(RouteResult::AllExhausted)
}

pub async fn opencode_status() -> Value {
    let Some(cli) = opencode_program() else {
        return json!({
            "available": false,
            "accounts": [],
            "error": "OpenCode CLI not found. Install OpenCode, sign in with `opencode auth login`, then reopen Relay."
        });
    };
    let creds = match opencode_credentials(&cli).await {
        Ok(c) => c,
        Err(e) => {
            return json!({
                "available": true,
                "executable": cli.path.to_string_lossy(),
                "accounts": [],
                "error": format!("{e:#}"),
                "hint": "Run `opencode auth login` in a terminal, then refresh."
            });
        }
    };
    let now = now_ms();
    let state = load_opencode_state();
    let active = creds.iter().find(|c| c.active).map(|c| c.label.clone());
    let accounts: Vec<Value> = creds
        .iter()
        .map(|c| {
            let stamp = state.routes.get(&c.label).copied();
            let exhausted = stamp.is_some_and(|t| now.saturating_sub(t) < FRESH_AFTER_MS);
            json!({
                "label": c.label,
                "active": c.active,
                "exhausted": exhausted,
                "exhausted_at": stamp,
            })
        })
        .collect();
    let mut usage = Value::Null;
    let mut usage_error = Value::Null;
    if active.is_some() {
        match opencode_usage_limits(&cli).await {
            Ok(v) => usage = v,
            Err(e) => usage_error = json!(format!("{e:#}")),
        }
    }
    let exhausted_now = usage_is_exhausted(&usage);
    json!({
        "available": true,
        "executable": cli.path.to_string_lossy(),
        "accounts": accounts,
        "active": active,
        "last_exhausted": state.last_exhausted,
        "usage": usage,
        "usage_exhausted": exhausted_now,
        "usage_error": usage_error,
    })
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct AgyBucket {
    pub id: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub window: Option<String>,
    pub remaining_fraction: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reset_time: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct AgyGroup {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub buckets: Vec<AgyBucket>,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct AgyUsage {
    pub groups: Vec<AgyGroup>,
    pub text: String,
}

pub fn parse_agy_usage(text: &str) -> Result<AgyUsage> {
    let trimmed = text.trim();
    let start = trimmed
        .find('{')
        .ok_or_else(|| anyhow!("Antigravity usage output was not JSON"))?;
    let end = trimmed.rfind('}').map(|i| i + 1).unwrap_or(trimmed.len());
    let v: Value = serde_json::from_str(&trimmed[start..end])
        .with_context(|| "Could not parse Antigravity usage output")?;
    let data = &v["command"]["data"];
    let mut groups = Vec::new();
    if let Some(items) = data["groups"].as_array() {
        for g in items {
            let mut buckets = Vec::new();
            if let Some(bs) = g["buckets"].as_array() {
                for b in bs {
                    buckets.push(AgyBucket {
                        id: b["id"].as_str().unwrap_or("").to_string(),
                        name: b["name"].as_str().unwrap_or("").to_string(),
                        window: b["window"].as_str().map(String::from),
                        remaining_fraction: b["remaining_fraction"].as_f64().unwrap_or(1.0),
                        reset_time: b["reset_time"].as_str().map(String::from),
                        description: b["description"].as_str().map(String::from),
                    });
                }
            }
            groups.push(AgyGroup {
                name: g["name"].as_str().unwrap_or("").to_string(),
                description: g["description"].as_str().map(String::from),
                buckets,
            });
        }
    }
    let text = v["response"]
        .as_str()
        .map(String::from)
        .unwrap_or_else(|| usage_summary(&groups));
    Ok(AgyUsage { groups, text })
}

pub fn usage_summary(groups: &[AgyGroup]) -> String {
    let mut parts = Vec::new();
    for g in groups {
        for b in &g.buckets {
            let pct = (b.remaining_fraction.clamp(0.0, 1.0) * 100.0).round() as i64;
            let mut line = format!("{} - {}: {pct}% remaining", g.name, b.name);
            if let Some(reset) = b.reset_time.as_ref() {
                line.push_str(&format!(" (resets {reset})"));
            }
            parts.push(line);
        }
    }
    parts.join("; ")
}

#[derive(Debug, Clone, Default)]
pub struct AgyLoginInfo {
    pub signed_in: bool,
    pub email: Option<String>,
    pub message: String,
}

pub fn parse_login_status(text: &str) -> AgyLoginInfo {
    for line in text.lines() {
        let lower = line.to_ascii_lowercase();
        if let Some(pos) = lower.find("signed in as") {
            let rest = line[pos + "signed in as".len()..].trim();
            let email = rest
                .split_whitespace()
                .next()
                .unwrap_or("")
                .trim_matches(|c: char| matches!(c, '.' | ',' | ';' | ':'))
                .to_string();
            if email.contains('@') {
                return AgyLoginInfo {
                    signed_in: true,
                    email: Some(email),
                    message: text.trim().chars().take(500).collect(),
                };
            }
        }
    }
    AgyLoginInfo {
        signed_in: false,
        email: None,
        message: text.trim().chars().take(500).collect(),
    }
}

async fn agy_login_status(cli: &CliProgram) -> Result<AgyLoginInfo> {
    let out = run_cli(cli, &["login", "--status"], Duration::from_secs(20)).await?;
    let mut info = parse_login_status(&out.text());
    // The CLI documents exit status as the source of truth, even when its
    // output format does not include an email address.
    info.signed_in = out.success;
    Ok(info)
}

async fn agy_usage(cli: &CliProgram) -> Result<AgyUsage> {
    let out = run_cli(cli, &["usage", "--json"], Duration::from_secs(25)).await?;
    if !out.success {
        bail!("Could not read Antigravity usage. {}", out.short_error());
    }
    parse_agy_usage(&out.stdout)
}

pub async fn agy_login_info() -> Result<AgyLoginInfo> {
    let cli = cli_program(ANTIGRAVITY)?;
    agy_login_status(&cli).await
}

pub async fn agy_usage_summary() -> Option<String> {
    let cli = agy_program()?;
    agy_usage(&cli)
        .await
        .ok()
        .map(|u| usage_summary(&u.groups))
}

pub fn format_agy_usage_report(email: Option<&str>, usage: &AgyUsage) -> String {
    let mut lines = Vec::new();
    let header = match email.filter(|e| !e.trim().is_empty()) {
        Some(e) => format!("Antigravity usage limit ({e})"),
        None => "Antigravity usage limit".to_string(),
    };
    lines.push(header);
    if !usage.groups.is_empty() {
        for group in &usage.groups {
            lines.push(String::new());
            lines.push(if group.name.trim().is_empty() {
                "Usage".to_string()
            } else {
                group.name.clone()
            });
            for bucket in &group.buckets {
                let pct = (bucket.remaining_fraction.clamp(0.0, 1.0) * 100.0).round() as i64;
                let name = if bucket.name.trim().is_empty() {
                    "Limit"
                } else {
                    bucket.name.as_str()
                };
                let mut line = format!("- {name}: {pct}% remaining");
                if let Some(reset) = bucket.reset_time.as_deref().filter(|s| !s.trim().is_empty()) {
                    line.push_str(&format!(" (resets {reset})"));
                }
                lines.push(line);
            }
        }
    } else if !usage.text.trim().is_empty() {
        lines.push(String::new());
        lines.push(usage.text.trim().to_string());
    } else {
        lines.push(String::new());
        lines.push("No usage limits were reported for this account.".to_string());
    }
    lines.join("\n")
}

pub async fn agy_usage_report() -> Result<String> {
    let Some(cli) = agy_program() else {
        bail!(
            "Antigravity CLI (agy) not found. Install Antigravity CLI (`agy`) and sign in, then try /usage-limit again."
        );
    };
    let (login, usage) = tokio::join!(agy_login_status(&cli), agy_usage(&cli));
    let info = login.ok();
    if info.as_ref().is_some_and(|i| !i.signed_in) {
        bail!(
            "Antigravity is not signed in. Open Relay, select Antigravity, and click Re-authenticate."
        );
    }
    let usage = usage?;
    let email = info.and_then(|i| i.email);
    Ok(format_agy_usage_report(email.as_deref(), &usage))
}

pub async fn antigravity_status() -> Value {
    let Some(cli) = agy_program() else {
        return json!({
            "available": false,
            "signed_in": false,
            "error": "Antigravity CLI (agy) not found. Install Antigravity CLI (`agy`) and sign in, then reopen Relay.",
            "login": login_snapshot(),
        });
    };
    let (login, usage) = tokio::join!(agy_login_status(&cli), agy_usage(&cli));
    let (signed_in, email, message, status_error) = match login {
        Ok(info) => (info.signed_in, info.email, info.message, Value::Null),
        Err(e) => (false, None, String::new(), json!(format!("{e:#}"))),
    };
    let (usage_value, usage_error) = match usage {
        Ok(u) => (json!(u), Value::Null),
        Err(e) => (Value::Null, json!(format!("{e:#}"))),
    };
    json!({
        "available": true,
        "executable": cli.path.to_string_lossy(),
        "signed_in": signed_in,
        "email": email,
        "message": message,
        "status_error": status_error,
        "usage": usage_value,
        "usage_error": usage_error,
        "login": login_snapshot(),
    })
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct LoginSnapshot {
    pub phase: String,
    pub url: Option<String>,
    pub message: Option<String>,
    pub email: Option<String>,
    pub started_at: u64,
    pub bubble: bool,
}

struct AgyLogin {
    phase: String,
    url: Option<String>,
    message: Option<String>,
    email: Option<String>,
    started_at: u64,
    bubble: bool,
    output: Arc<AsyncMutex<String>>,
    child: Option<Child>,
    stdin: Option<ChildStdin>,
}

impl Default for AgyLogin {
    fn default() -> Self {
        Self {
            phase: "idle".into(),
            url: None,
            message: None,
            email: None,
            started_at: 0,
            bubble: false,
            output: Arc::new(AsyncMutex::new(String::new())),
            child: None,
            stdin: None,
        }
    }
}

fn login_mutex() -> &'static AsyncMutex<AgyLogin> {
    static LOGIN: OnceLock<AsyncMutex<AgyLogin>> = OnceLock::new();
    LOGIN.get_or_init(|| AsyncMutex::new(AgyLogin::default()))
}

fn snapshot_store() -> &'static Mutex<LoginSnapshot> {
    static SNAP: OnceLock<Mutex<LoginSnapshot>> = OnceLock::new();
    SNAP.get_or_init(|| {
        Mutex::new(LoginSnapshot {
            phase: "idle".into(),
            ..Default::default()
        })
    })
}

fn publish_login(login: &AgyLogin) {
    *snapshot_store().lock().unwrap() = LoginSnapshot {
        phase: login.phase.clone(),
        url: login.url.clone(),
        message: login.message.clone(),
        email: login.email.clone(),
        started_at: login.started_at,
        bubble: login.bubble,
    };
}

pub fn login_snapshot() -> LoginSnapshot {
    snapshot_store().lock().unwrap().clone()
}

pub fn extract_url(text: &str) -> Option<String> {
    for prefix in ["https://", "http://"] {
        let mut offset = 0;
        while let Some(found) = text[offset..].find(prefix) {
            let start = offset + found;
            let rest = &text[start..];
            let end = rest
                .char_indices()
                .find(|(_, c)| c.is_whitespace() || matches!(c, '"' | '\'' | '<' | '>' | ')' | ']'))
                .map(|(i, _)| i);
            // Output arrives in arbitrary chunks; never open a partial OAuth URL.
            let Some(end) = end else { break };
            let url = rest[..end]
                .trim_end_matches(|c: char| matches!(c, '.' | ',' | ';'))
                .to_string();
            if url.len() > prefix.len() + 4 {
                return Some(url);
            }
            offset = start + prefix.len();
        }
    }
    None
}

fn sanitized_tail(text: &str, max: usize) -> String {
    let kept: Vec<&str> = text
        .split_whitespace()
        .filter(|w| !w.to_ascii_lowercase().contains("http://") && !w.to_ascii_lowercase().contains("https://"))
        .collect();
    let joined = kept.join(" ");
    let chars: Vec<char> = joined.chars().collect();
    if chars.len() <= max {
        joined
    } else {
        chars[chars.len() - max..].iter().collect()
    }
}

pub fn open_url(url: &str) -> Result<()> {
    std::process::Command::new("rundll32.exe")
        .args(["url.dll,FileProtocolHandler", url])
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .with_context(|| "Could not open the default browser")?;
    Ok(())
}

fn spawn_output_reader<R: tokio::io::AsyncRead + Unpin + Send + 'static>(
    mut reader: R,
    output: Arc<AsyncMutex<String>>,
) {
    tokio::spawn(async move {
        let mut buf = [0u8; 4096];
        loop {
            match reader.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    let chunk = String::from_utf8_lossy(&buf[..n]).into_owned();
                    let mut text = output.lock().await;
                    if text.len() < 64 * 1024 {
                        text.push_str(&chunk);
                    }
                }
            }
        }
    });
}

pub async fn antigravity_login_start() -> Result<LoginSnapshot> {
    let cli = cli_program(ANTIGRAVITY)?;
    let mut login = login_mutex().lock().await;
    if login.child.is_some()
        && matches!(login.phase.as_str(), "starting" | "awaiting_code" | "submitting")
    {
        return Ok(login_snapshot());
    }
    if let Some(mut old) = login.child.take() {
        let _ = old.start_kill();
    }
    login.stdin = None;
    login.phase = "starting".into();
    login.url = None;
    login.email = None;
    login.bubble = true;
    login.started_at = now_ms();
    login.output = Arc::new(AsyncMutex::new(String::new()));
    login.message = Some("Signing out of the current Antigravity account…".into());
    publish_login(&login);

    let _ = run_cli(&cli, &["logout"], Duration::from_secs(30)).await;

    let mut cmd = cli.command(&["login", "--no-browser"]);
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .creation_flags(CREATE_NO_WINDOW);
    let mut child = cmd
        .spawn()
        .with_context(|| "Could not start `agy login --no-browser`")?;
    let stdout = child.stdout.take().context("Missing agy login stdout")?;
    let stderr = child.stderr.take().context("Missing agy login stderr")?;
    let stdin = child.stdin.take().context("Missing agy login stdin")?;
    spawn_output_reader(stdout, login.output.clone());
    spawn_output_reader(stderr, login.output.clone());
    login.child = Some(child);
    login.stdin = Some(stdin);
    login.message = Some("Waiting for the Google sign-in URL from Antigravity…".into());
    publish_login(&login);

    let deadline = tokio::time::Instant::now() + Duration::from_secs(35);
    let mut exited = None;
    loop {
        let out = login.output.lock().await.clone();
        if let Some(url) = extract_url(&out) {
            login.url = Some(url);
            break;
        }
        if let Some(child) = login.child.as_mut() {
            if let Ok(Some(status)) = child.try_wait() {
                exited = Some(status);
            }
        }
        if exited.is_some() || tokio::time::Instant::now() >= deadline {
            break;
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
    }

    let Some(url) = login.url.clone() else {
        let out = login.output.lock().await.clone();
        let tail = sanitized_tail(&out, 500);
        if let Some(status) = exited {
            login.child = None;
            login.stdin = None;
            login.phase = "error".into();
            login.bubble = true;
            login.message = Some(if tail.is_empty() {
                format!("Antigravity sign-in exited before opening the browser ({status}).")
            } else {
                format!("Antigravity sign-in failed ({status}): {tail}")
            });
        } else {
            if let Some(mut child) = login.child.take() {
                let _ = child.start_kill();
            }
            login.stdin = None;
            login.phase = "error".into();
            login.bubble = true;
            login.message = Some(
                "Timed out waiting for the Google sign-in URL from Antigravity CLI. Try Re-authenticate again."
                    .into(),
            );
        }
        publish_login(&login);
        return Ok(login_snapshot());
    };

    login.phase = "awaiting_code".into();
    login.bubble = true;
    login.message = Some(
        "Choose your Google account in the browser, then paste the authorization code or the full callback URL below."
            .into(),
    );
    publish_login(&login);
    if let Err(e) = open_url(&url) {
        login.message = Some(format!(
            "Open the sign-in page in your browser, then paste the authorization code below. ({e})"
        ));
        publish_login(&login);
    }
    Ok(login_snapshot())
}

pub async fn antigravity_login_submit(code: &str) -> Result<LoginSnapshot> {
    let code = code.trim().to_string();
    let mut login = login_mutex().lock().await;
    if login.phase == "submitting" {
        return Ok(login_snapshot());
    }
    if login.phase != "awaiting_code" || login.child.is_none() || login.stdin.is_none() {
        return Ok(login_snapshot());
    }
    if code.is_empty() {
        login.message = Some("Paste the authorization code or the full callback URL.".into());
        publish_login(&login);
        return Ok(login_snapshot());
    }
    let baseline = login.output.lock().await.len();
    let write_result = {
        let stdin = login.stdin.as_mut().unwrap();
        async {
            stdin.write_all(code.as_bytes()).await?;
            stdin.write_all(b"\n").await?;
            stdin.flush().await
        }
        .await
    };
    if let Err(e) = write_result {
        login.phase = "error".into();
        login.bubble = true;
        login.message = Some(format!("Could not send the code to Antigravity: {e}"));
        publish_login(&login);
        return Ok(login_snapshot());
    }
    login.phase = "submitting".into();
    login.bubble = true;
    login.message = Some("Waiting for Antigravity to finish sign-in…".into());
    publish_login(&login);

    let deadline = tokio::time::Instant::now() + Duration::from_secs(90);
    let mut exited = None;
    let mut recoverable: Option<String> = None;
    loop {
        if let Some(child) = login.child.as_mut() {
            if let Ok(Some(status)) = child.try_wait() {
                exited = Some(status);
            }
        }
        if exited.is_some() {
            break;
        }
        {
            let out = login.output.lock().await;
            if out.len() > baseline {
                let new = &out[baseline..];
                let lower = new.to_ascii_lowercase();
                if lower.contains("paste the authorization code")
                    || lower.contains("invalid")
                    || lower.contains("invalid_grant")
                    || lower.contains("expired")
                    || lower.contains("denied")
                    || lower.contains("error:")
                {
                    recoverable = Some(sanitized_tail(new, 500));
                }
            }
        }
        if recoverable.is_some() || tokio::time::Instant::now() >= deadline {
            break;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }

    if let Some(status) = exited {
        tokio::time::sleep(Duration::from_millis(200)).await;
        let out = login.output.lock().await.clone();
        let new = out.get(baseline..).unwrap_or("").to_string();
        let cli = cli_program(ANTIGRAVITY)?;
        let info = agy_login_status(&cli).await?;
        if info.signed_in {
            let email = info.email.clone().unwrap_or_default();
            login.phase = "done".into();
            login.bubble = false;
            login.email = info.email;
            login.url = None;
            login.child = None;
            login.stdin = None;
            login.message = Some(format!("Signed in as {email}."));
            publish_login(&login);
            return Ok(login_snapshot());
        }
        let tail = sanitized_tail(&new, 500);
        login.phase = "error".into();
        login.bubble = true;
        login.url = None;
        login.child = None;
        login.stdin = None;
        login.message = Some(if tail.is_empty() {
            format!("Antigravity sign-in did not complete ({status}).")
        } else {
            format!("Antigravity sign-in did not complete ({status}): {tail}")
        });
        publish_login(&login);
        return Ok(login_snapshot());
    }

    if let Some(tail) = recoverable {
        let still_running = login
            .child
            .as_mut()
            .is_some_and(|child| matches!(child.try_wait(), Ok(None)));
        if still_running {
            login.phase = "awaiting_code".into();
            login.bubble = true;
            login.message = Some(if tail.is_empty() {
                "Google did not accept that code. Paste a new code or open the browser again.".into()
            } else {
                format!("Google did not accept that code: {tail}. Paste a new code or click Open browser.")
            });
            publish_login(&login);
            return Ok(login_snapshot());
        }
    }

    if let Some(mut child) = login.child.take() {
        let _ = child.start_kill();
    }
    login.stdin = None;
    login.phase = "error".into();
    login.bubble = true;
    login.message = Some(
        "Timed out waiting for Antigravity sign-in to finish. Click Re-authenticate to try again."
            .into(),
    );
    publish_login(&login);
    Ok(login_snapshot())
}

pub async fn antigravity_login_cancel() -> Result<LoginSnapshot> {
    let mut login = login_mutex().lock().await;
    if let Some(mut child) = login.child.take() {
        let _ = child.start_kill();
        let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
    }
    login.stdin = None;
    login.url = None;
    login.phase = "cancelled".into();
    login.bubble = false;
    login.message = Some("Antigravity sign-in cancelled.".into());
    publish_login(&login);
    Ok(login_snapshot())
}

pub fn antigravity_login_open() -> Result<LoginSnapshot> {
    let snapshot = login_snapshot();
    let url = snapshot
        .url
        .clone()
        .context("No Antigravity sign-in page is waiting. Click Re-authenticate first.")?;
    open_url(&url)?;
    Ok(snapshot)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CatalogModel {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub efforts: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct CatalogEntry {
    #[serde(default)]
    updated_at: u64,
    #[serde(default)]
    models: Vec<CatalogModel>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct CatalogFile {
    #[serde(default)]
    providers: BTreeMap<String, CatalogEntry>,
}

static CATALOG_LOCK: Mutex<()> = Mutex::new(());

fn catalog_path() -> Result<PathBuf> {
    Ok(local_dir()?.join("cli-catalog.json"))
}

fn read_catalog() -> CatalogFile {
    catalog_path()
        .ok()
        .and_then(|p| fs::read(p).ok())
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

fn write_catalog(file: &CatalogFile) -> Result<()> {
    let path = catalog_path()?;
    fs::create_dir_all(path.parent().unwrap())?;
    storage::atomic(&path, &serde_json::to_vec_pretty(file)?)
}

/// Returns cached effort levels (without Relay's synthetic `default`) for a
/// fully qualified Relay model id such as `OpenCode/opencode/...`.
pub fn catalog_efforts(outer_id: &str) -> Option<Vec<String>> {
    efforts_from_catalog(&read_catalog(), outer_id)
}

fn efforts_from_catalog(file: &CatalogFile, outer_id: &str) -> Option<Vec<String>> {
    let (provider, bare) = outer_id.split_once('/')?;
    let entry = file.providers.get(provider)?;
    let model = entry.models.iter().find(|m| m.id == bare)?;
    Some(
        model
            .efforts
            .iter()
            .filter(|e| e.as_str() != "default" && !e.is_empty())
            .cloned()
            .collect(),
    )
}

fn cached_ids(provider: &str) -> Option<Vec<String>> {
    let file = read_catalog();
    let entry = file.providers.get(provider)?;
    if entry.models.is_empty() {
        return None;
    }
    let mut ids: Vec<String> = entry.models.iter().map(|m| m.id.clone()).collect();
    ids.sort();
    ids.dedup();
    Some(ids)
}

pub async fn catalog_ids(provider: &str, refresh: bool) -> Result<Vec<String>> {
    let now = now_ms();
    let file = read_catalog();
    let entry = file.providers.get(provider);
    let fresh = entry.is_some_and(|e| {
        !e.models.is_empty() && now.saturating_sub(e.updated_at) < CATALOG_TTL_MS
    });
    if !refresh && fresh {
        if let Some(ids) = cached_ids(provider) {
            return Ok(ids);
        }
    }
    match discover_live(provider).await {
        Ok(models) if !models.is_empty() => {
            // Save the freshly discovered catalog atomically under a process lock.
            let _guard = CATALOG_LOCK.lock().unwrap();
            let mut latest = read_catalog();
            latest.providers.insert(
                provider.to_string(),
                CatalogEntry {
                    updated_at: now,
                    models: models.clone(),
                },
            );
            let _ = write_catalog(&latest);
            let mut ids: Vec<String> = models.into_iter().map(|m| m.id).collect();
            ids.sort();
            ids.dedup();
            Ok(ids)
        }
        Ok(_) => {
            if !refresh {
                if let Some(ids) = cached_ids(provider) {
                    return Ok(ids);
                }
            }
            bail!("The {provider} CLI returned no models.")
        }
        Err(e) => {
            if !refresh {
                if let Some(ids) = cached_ids(provider) {
                    return Ok(ids);
                }
            }
            Err(e)
        }
    }
}

pub async fn spawn_acp(
    provider: &str,
    cwd: &Path,
) -> Result<(AcpClient, mpsc::UnboundedReceiver<Value>)> {
    let cli = cli_program(provider)?;
    let mut args = cli.prefix.clone();
    args.push("acp".to_string());
    AcpClient::spawn(&cli.program, &args, Some(cwd))
}

fn collect_select_options(v: &Value, out: &mut Vec<(String, String)>) {
    let Some(items) = v.as_array() else {
        return;
    };
    for item in items {
        if let Some(value) = item["value"].as_str() {
            let name = item["name"].as_str().unwrap_or(value).to_string();
            out.push((value.to_string(), name));
        } else if let Some(nested) = item.get("options") {
            collect_select_options(nested, out);
        }
    }
}

fn thought_level(config_options: &[Value]) -> Option<(String, Vec<String>)> {
    let option = config_options.iter().find(|o| {
        o["category"].as_str() == Some("thought_level")
            || matches!(
                o["id"].as_str(),
                Some("thought_level" | "effort" | "reasoning_effort")
            )
    })?;
    let id = option["id"].as_str()?.to_string();
    let mut pairs = Vec::new();
    collect_select_options(&option["options"], &mut pairs);
    let mut levels: Vec<String> = Vec::new();
    for (value, _) in pairs {
        if value != "default" && !levels.contains(&value) {
            levels.push(value);
        }
    }
    Some((id, levels))
}

async fn discover_live_inner(
    provider: &str,
    cwd: &Path,
) -> Result<Vec<CatalogModel>> {
    let (client, _events) = spawn_acp(provider, cwd).await?;
    let init = client
        .initialize()
        .await
        .map_err(|e| anyhow!("{provider} CLI could not initialize ACP: {e}"))?;
    let _ = init;
    let session = client
        .request(
            "session/new",
            json!({"cwd": cwd.to_string_lossy(), "mcpServers": []}),
            Duration::from_secs(45),
        )
        .await
        .map_err(|e| anyhow!("{provider} CLI could not create a discovery session: {e}"))?;
    let session_id = session["sessionId"]
        .as_str()
        .context("CLI did not return an ACP session id")?
        .to_string();
    let config_options = session["configOptions"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let model_option = config_options
        .iter()
        .find(|o| o["id"].as_str() == Some("model") || o["category"].as_str() == Some("model"))
        .context("CLI session did not advertise a model selector")?;
    let mut pairs = Vec::new();
    collect_select_options(&model_option["options"], &mut pairs);
    let mut seen = std::collections::HashSet::new();
    let mut models = Vec::new();
    for (value, name) in pairs {
        if value.trim().is_empty() || !seen.insert(value.clone()) {
            continue;
        }
        let mut efforts = Vec::new();
        if let Ok(result) = client
            .request(
                "session/set_config_option",
                json!({"sessionId": session_id, "configId": "model", "value": value}),
                Duration::from_secs(20),
            )
            .await
        {
            let opts = result["configOptions"]
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            if let Some((_, levels)) = thought_level(opts) {
                efforts = levels;
            }
        }
        models.push(CatalogModel {
            id: value,
            name,
            efforts,
        });
    }
    client.kill().await;
    Ok(models)
}

pub async fn discover_live(provider: &str) -> Result<Vec<CatalogModel>> {
    let cwd = env::temp_dir();
    match tokio::time::timeout(
        Duration::from_secs(75),
        discover_live_inner(provider, &cwd),
    )
    .await
    {
        Ok(result) => result,
        Err(_) => bail!("Timed out discovering {provider} models from its CLI."),
    }
}





#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_opencode_credentials() {
        let v = json!({"data": [
            {"integrationID": "opencode", "label": " Personal ", "active": true},
            {"integrationID": "OpenCode", "label": "Work", "active": false},
            {"integrationID": "other", "label": "Ignored", "active": true},
            {"integrationID": "opencode", "label": "Work", "active": true},
            {"integrationID": "opencode", "label": "  ", "active": true}
        ]});
        let creds = parse_credentials(&v);
        assert_eq!(
            creds,
            vec![
                CredentialInfo { label: "Personal".into(), active: true },
                CredentialInfo { label: "Work".into(), active: false }
            ]
        );
        assert!(parse_credentials(&json!({})).is_empty());
    }

    #[test]
    fn parses_usage_limits_wrapped_in_text() {
        let v = parse_usage_limits("notice\n{\"data\":{\"budgets\":[]}}\ndone").unwrap();
        assert_eq!(v["data"]["budgets"], json!([]));
        assert!(parse_usage_limits("not json").is_err());
    }

    #[test]
    fn detects_exhausted_usage_payloads() {
        assert!(usage_is_exhausted(&json!({"remaining_fraction": 0})));
        assert!(usage_is_exhausted(&json!({"remaining": "0%"})));
        assert!(usage_is_exhausted(&json!({"data": {"workspace": {"remaining": 0}}})));
        assert!(usage_is_exhausted(&json!({"used": 10, "limit": 10})));
        assert!(usage_is_exhausted(&json!({"used_percent": 100})));
        assert!(usage_is_exhausted(&json!({"status": "exhausted"})));
        assert!(usage_is_exhausted(&json!({"exhausted": true})));
        assert!(usage_is_exhausted(&json!({"budgets": [{"remaining": 0}]})));
        assert!(usage_is_exhausted(&json!("Usage limit reached")));

        assert!(!usage_is_exhausted(&json!({"data": {"workspace": {"a": 1}, "budgets": []}})));
        assert!(!usage_is_exhausted(&json!({"remaining": 0.5})));
        assert!(!usage_is_exhausted(&json!({"used": 0, "limit": 0})));
        assert!(!usage_is_exhausted(&json!({"used_percent": 99.9})));
        assert!(!usage_is_exhausted(&Value::Null));
    }

    #[test]
    fn classifies_usage_limit_errors() {
        assert!(is_usage_limit_error("You have reached your usage limit for today"));
        assert!(is_usage_limit_error("HTTP 429 Too Many Requests"));
        assert!(is_usage_limit_error("error: insufficient_quota"));
        assert!(is_usage_limit_error(
            "Internal error: Free usage limit reached. Connect a provider or subscribe to OpenCode Go to keep going, or switch models. [{\"service\":\"session\",\"errorName\":\"provider.free-limit\",\"status\":429}]"
        ));
        assert!(!is_usage_limit_error("model not found"));
        assert!(!is_usage_limit_error("401 unauthorized"));
    }

    #[test]
    fn keeps_active_account_when_it_is_usable() {
        let accounts = vec!["A".to_string(), "B".to_string()];
        let now = 100_000_000_000;
        let state = OpenCodeState::default();
        assert_eq!(
            choose_opencode_account(&accounts, Some("B"), &state, now),
            Some("B".into())
        );

        let mut state = OpenCodeState::default();
        mark_opencode_exhausted(&mut state, "B", now - 1_000);
        assert_eq!(
            choose_opencode_account(&accounts, Some("B"), &state, now),
            Some("A".into())
        );
    }

    #[test]
    fn routes_to_never_exhausted_then_oldest_exhaustion() {
        let now = 100_000_000_000;
        let accounts = vec!["A".to_string(), "B".to_string(), "C".to_string()];
        let state = OpenCodeState {
            routes: BTreeMap::from([("A".into(), 10), ("B".into(), now - 1_000)]),
            last_exhausted: Some("B".into()),
            updated_at: now - 1_000,
        };
        assert_eq!(
            choose_opencode_account(&accounts, Some("B"), &state, now),
            Some("C".into())
        );

        let state = OpenCodeState {
            routes: BTreeMap::from([("A".into(), 10), ("B".into(), 20)]),
            last_exhausted: Some("B".into()),
            updated_at: 20,
        };
        assert_eq!(
            choose_opencode_account(&accounts[..2], None, &state, now),
            Some("A".into())
        );
    }

    #[test]
    fn avoids_the_most_recently_exhausted_account_on_ties() {
        let now = 100_000_000_000;
        let accounts = vec!["A".to_string(), "B".to_string()];
        let state = OpenCodeState {
            routes: BTreeMap::from([("A".into(), 10), ("B".into(), 10)]),
            last_exhausted: Some("B".into()),
            updated_at: 10,
        };
        assert_eq!(
            choose_opencode_account(&accounts, None, &state, now),
            Some("A".into())
        );
    }

    #[test]
    fn returns_none_when_every_account_is_exhausted() {
        let now = 100_000_000_000;
        let accounts = vec!["A".to_string(), "B".to_string()];
        let mut state = OpenCodeState::default();
        mark_opencode_exhausted(&mut state, "A", now - 2_000);
        mark_opencode_exhausted(&mut state, "B", now - 1_000);
        assert_eq!(choose_opencode_account(&accounts, Some("A"), &state, now), None);
        assert_eq!(choose_opencode_account(&[], Some("A"), &state, now), None);
    }

    #[test]
    fn prunes_expired_exhaustion_and_recomputes_last() {
        let now = 100_000_000_000;
        let mut state = OpenCodeState {
            routes: BTreeMap::from([
                ("A".into(), now - FRESH_AFTER_MS - 1),
                ("B".into(), now - 1_000),
            ]),
            last_exhausted: Some("A".into()),
            updated_at: 1,
        };
        assert!(prune_opencode_state(&mut state, now));
        assert!(!state.routes.contains_key("A"));
        assert_eq!(state.last_exhausted.as_deref(), Some("B"));
        assert!(!prune_opencode_state(&mut state, now));

        let mut empty = OpenCodeState {
            routes: BTreeMap::from([("A".into(), 1)]),
            last_exhausted: Some("A".into()),
            updated_at: 1,
        };
        assert!(prune_opencode_state(&mut empty, now));
        assert!(empty.routes.is_empty());
        assert_eq!(empty.last_exhausted, None);
    }

    #[test]
    fn tracks_mark_and_clear_exhaustion() {
        let mut state = OpenCodeState::default();
        mark_opencode_exhausted(&mut state, "A", 1_000);
        mark_opencode_exhausted(&mut state, "B", 2_000);
        assert_eq!(state.last_exhausted.as_deref(), Some("B"));
        clear_opencode_exhausted(&mut state, "B", 3_000);
        assert_eq!(state.last_exhausted.as_deref(), Some("A"));
        assert!(!state.routes.contains_key("B"));
        clear_opencode_exhausted(&mut state, "A", 4_000);
        assert_eq!(state.last_exhausted, None);
        assert!(state.routes.is_empty());
    }

    #[test]
    fn extracts_antigravity_sign_in_url() {
        let text = "Open this URL in a browser to sign in with Google:\nhttps://accounts.google.com/o/oauth2/v2/auth?client_id=1&x=abc\nPaste the authorization code";
        assert_eq!(
            extract_url(text).as_deref(),
            Some("https://accounts.google.com/o/oauth2/v2/auth?client_id=1&x=abc")
        );
        assert_eq!(
            extract_url("Visit \"http://localhost:1234/callback\" now.").as_deref(),
            Some("http://localhost:1234/callback")
        );
        assert_eq!(extract_url("no link here"), None);
        assert_eq!(extract_url("Visit https://accounts.google.com/partial"), None);
    }

    #[test]
    fn parses_login_status() {
        let info = parse_login_status("Signed in as tareq@example.com\nToken valid");
        assert!(info.signed_in);
        assert_eq!(info.email.as_deref(), Some("tareq@example.com"));
        let out = parse_login_status("Not signed in. Run `agy login`.");
        assert!(!out.signed_in);
        assert_eq!(out.email, None);
    }

    #[test]
    fn parses_antigravity_usage() {
        let text = r#"{
          "command": {"data": {"groups": [{
            "name": "Gemini",
            "buckets": [{
              "id": "weekly", "name": "Weekly", "window": "7d",
              "remaining_fraction": 0.523, "reset_time": "2026-12-30T14:34:28Z"
            }]
          }]}},
          "response": "Gemini Weekly: 52% remaining"
        }"#;
        let usage = parse_agy_usage(text).unwrap();
        assert_eq!(usage.groups.len(), 1);
        assert_eq!(usage.groups[0].buckets[0].remaining_fraction, 0.523);
        assert_eq!(usage.text, "Gemini Weekly: 52% remaining");
        let summary = usage_summary(&usage.groups);
        assert!(summary.contains("Gemini - Weekly: 52% remaining"));
        assert!(summary.contains("resets 2026-12-30T14:34:28Z"));
        let report = format_agy_usage_report(Some("user@example.com"), &usage);
        assert!(report.contains("Antigravity usage limit (user@example.com)"));
        assert!(report.contains("52% remaining"));
        assert!(report.contains("2026-12-30T14:34:28Z"));
        assert!(parse_agy_usage("not json").is_err());
    }

    #[tokio::test]
    #[ignore = "requires installed and signed-in OpenCode and Antigravity CLIs"]
    async fn discovers_live_cli_catalogs() {
        let oc = discover_live(OPENCODE).await.unwrap();
        assert!(oc.iter().any(|m| m.id == "opencode/deepseek-v4.1-flash-free"));
        let deepseek = oc
            .iter()
            .find(|m| m.id == "opencode/deepseek-v4.1-flash-free")
            .unwrap();
        assert_eq!(deepseek.efforts, vec!["low", "high", "max"]);
        let agy = discover_live(ANTIGRAVITY).await.unwrap();
        assert_eq!(
            agy.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
            vec!["gemini-helium", "gemini-4-hydrogen"]
        );
        assert_eq!(agy[0].efforts, vec!["low", "medium", "high", "xhigh"]);

        let oc_status = opencode_status().await;
        assert_eq!(oc_status["available"], json!(true));
        let accounts = oc_status["accounts"].as_array().unwrap();
        assert!(!accounts.is_empty());
        assert!(accounts.iter().any(|a| a["active"] == json!(true)));
        assert!(accounts.iter().all(|a| {
            a.get("label").is_some() && a.get("value").is_none() && a.get("refresh").is_none()
        }));

        let agy_status = antigravity_status().await;
        assert_eq!(agy_status["available"], json!(true));
        assert_eq!(agy_status["signed_in"], json!(true));
        assert!(
            agy_status["usage"]["groups"]
                .as_array()
                .is_some_and(|g| !g.is_empty())
        );
    }

    #[test]
    fn reads_cached_catalog_efforts() {
        let file = CatalogFile {
            providers: BTreeMap::from([(
                "OpenCode".into(),
                CatalogEntry {
                    updated_at: 1,
                    models: vec![CatalogModel {
                        id: "opencode/x".into(),
                        name: "X".into(),
                        efforts: vec![
                            "default".into(),
                            "low".into(),
                            "high".into(),
                            "".into(),
                        ],
                    }],
                },
            )]),
        };
        assert_eq!(
            efforts_from_catalog(&file, "OpenCode/opencode/x"),
            Some(vec!["low".to_string(), "high".to_string()])
        );
        assert_eq!(efforts_from_catalog(&file, "OpenCode/opencode/y"), None);
        assert_eq!(efforts_from_catalog(&file, "Antigravity/gemini-helium"), None);
        assert_eq!(efforts_from_catalog(&file, "invalid"), None);
    }
}
