use crate::{
    acp::{Input, error, send, update},
    acp_client::AcpClient,
    cli,
    providers::cli_provider,
    skills::{self, SkillStore},
};
use anyhow::{Context, Result, anyhow, bail, ensure};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};
use tokio::sync::{mpsc, oneshot};

pub struct Bridge {
    provider: String,
    account: Option<String>,
    session_id: String,
    applied: Option<(String, String)>,
    default_skill_injected: bool,
    resumed: bool,
    client: AcpClient,
    events: mpsc::UnboundedReceiver<Value>,
    alive: bool,
}

#[derive(serde::Deserialize, serde::Serialize)]
pub struct SessionHint {
    provider: String,
    id: String,
}

impl Bridge {
    pub fn session_hint(&self) -> SessionHint {
        SessionHint {
            provider: self.provider.clone(),
            id: self.session_id.clone(),
        }
    }

    async fn kill(&mut self) {
        self.alive = false;
        self.client.kill().await;
    }

    fn stderr_tail(&self) -> String {
        self.client.stderr_tail()
    }

    async fn apply_config(&mut self, model: &str, effort: &str) -> Result<()> {
        if self
            .applied
            .as_ref()
            .is_some_and(|(m, e)| m == model && e == effort)
        {
            return Ok(());
        }
        let (provider, bare) = model
            .split_once('/')
            .with_context(|| format!("Invalid model id `{model}`"))?;
        let result = self
            .client
            .request(
                "session/set_config_option",
                json!({"sessionId": self.session_id, "configId": "model", "value": bare}),
                Duration::from_secs(30),
            )
            .await
            .map_err(|e| {
                anyhow!(
                    "{provider} could not select model `{bare}`. Refresh models in Relay and try again. ({e})"
                )
            })?;
        let options: Vec<Value> = result["configOptions"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let desired = if provider == cli::ANTIGRAVITY {
            if effort.is_empty() || effort == "default" {
                "high"
            } else {
                effort
            }
        } else if effort.is_empty() {
            "default"
        } else {
            effort
        };
        if let Some(option) = options
            .iter()
            .find(|o| o["category"].as_str() == Some("thought_level"))
        {
            let id = option["id"]
                .as_str()
                .context("CLI effort option is missing an id")?;
            let values = option_values(option);
            let current = option["currentValue"].as_str().unwrap_or("");
            if values.iter().any(|v| v == desired) {
                if current != desired {
                    self.client
                        .request(
                            "session/set_config_option",
                            json!({"sessionId": self.session_id, "configId": id, "value": desired}),
                            Duration::from_secs(30),
                        )
                        .await
                        .map_err(|e| {
                            anyhow!(
                                "{provider} could not set reasoning effort `{desired}`: {e}"
                            )
                        })?;
                }
            } else if desired != "default" && !(provider == cli::ANTIGRAVITY && effort == "default")
            {
                bail!(
                    "{provider} does not support reasoning effort `{desired}` for `{bare}`. Pick another effort in T3 Code, or refresh models in Relay."
                );
            }
        } else if !effort.is_empty() && effort != "default" {
            bail!(
                "{provider} model `{bare}` does not support reasoning effort. Choose Default effort in T3 Code."
            );
        }
        self.applied = Some((model.to_string(), effort.to_string()));
        Ok(())
    }

    async fn start(
        provider: &str,
        cwd: &str,
        account: Option<String>,
        previous_session: Option<String>,
        model: &str,
        effort: &str,
    ) -> Result<Bridge> {
        let cwd_path = if !cwd.is_empty() && Path::new(cwd).is_dir() {
            PathBuf::from(cwd)
        } else {
            std::env::temp_dir()
        };
        let (client, mut events) = cli::spawn_acp(provider, &cwd_path).await?;
        if let Err(e) = client.initialize().await {
            let tail = client.stderr_tail();
            client.kill().await;
            bail!(
                "{provider} CLI did not complete ACP initialization: {e}{}",
                tail_suffix(&tail)
            );
        }
        let mut session_id = None;
        let mut resumed = false;
        if let Some(old) = previous_session.filter(|s| !s.is_empty()) {
            let loaded = client
                .request(
                    "session/load",
                    json!({"sessionId": old, "cwd": cwd_path.to_string_lossy(), "mcpServers": []}),
                    Duration::from_secs(60),
                )
                .await;
            if loaded.is_ok() {
                session_id = Some(old);
                resumed = true;
                drain_events(&mut events).await;
            }
        }
        if session_id.is_none() {
            match client
                .request(
                    "session/new",
                    json!({"cwd": cwd_path.to_string_lossy(), "mcpServers": []}),
                    Duration::from_secs(60),
                )
                .await
            {
                Ok(v) => {
                    session_id = Some(
                        v["sessionId"]
                            .as_str()
                            .context("CLI session/new did not return a sessionId")?
                            .to_string(),
                    );
                }
                Err(e) => {
                    let tail = client.stderr_tail();
                    client.kill().await;
                    bail!(
                        "Could not start a {provider} ACP session: {e}{}",
                        tail_suffix(&tail)
                    );
                }
            }
        }
        let mut bridge = Bridge {
            provider: provider.to_string(),
            account,
            session_id: session_id.unwrap(),
            applied: None,
            default_skill_injected: resumed,
            resumed,
            client,
            events,
            alive: true,
        };
        if let Err(e) = bridge.apply_config(model, effort).await {
            bridge.kill().await;
            return Err(e);
        }
        drain_events(&mut bridge.events).await;
        Ok(bridge)
    }
}

fn tail_suffix(tail: &str) -> String {
    let tail = tail.trim();
    if tail.is_empty() {
        String::new()
    } else {
        let clipped: String = tail.chars().rev().take(700).collect::<String>().chars().rev().collect();
        format!(" Process output: {clipped}")
    }
}

fn option_values(option: &Value) -> Vec<String> {
    fn collect(v: &Value, out: &mut Vec<String>) {
        if let Some(items) = v.as_array() {
            for item in items {
                if let Some(value) = item["value"].as_str() {
                    if !out.iter().any(|x| x == value) {
                        out.push(value.to_string());
                    }
                } else if let Some(nested) = item.get("options") {
                    collect(nested, out);
                }
            }
        }
    }
    let mut out = Vec::new();
    collect(&option["options"], &mut out);
    out
}

async fn drain_events(events: &mut mpsc::UnboundedReceiver<Value>) {
    tokio::time::sleep(Duration::from_millis(80)).await;
    while events.try_recv().is_ok() {}
    tokio::time::sleep(Duration::from_millis(40)).await;
    while events.try_recv().is_ok() {}
}

async fn ensure_bridge(
    provider: &str,
    cwd: &str,
    model: &str,
    effort: &str,
    account: Option<String>,
    session_hint: &mut Option<String>,
    slot: &mut Option<Bridge>,
) -> Result<()> {
    let reusable = slot.as_ref().is_some_and(|b| {
        b.alive
            && b.provider == provider
            && b.account == account
            && !b.client.is_closed()
    });
    if reusable {
        let bridge = slot.as_mut().unwrap();
        *session_hint = Some(bridge.session_id.clone());
        bridge.apply_config(model, effort).await?;
        return Ok(());
    }
    if let Some(mut old) = slot.take() {
        if old.provider == provider {
            *session_hint = Some(old.session_id.clone());
        }
        old.kill().await;
    }
    let bridge = Bridge::start(
        provider,
        cwd,
        account,
        session_hint.clone(),
        model,
        effort,
    )
    .await?;
    *session_hint = Some(bridge.session_id.clone());
    *slot = Some(bridge);
    Ok(())
}

pub async fn turn(
    sid: &str,
    cwd: &str,
    model: &str,
    effort: &str,
    bridge_slot: &mut Option<Bridge>,
    saved_hint: Option<&SessionHint>,
    skill_store: &SkillStore,
    p: &Value,
    rx: &mut Input,
) -> Result<&'static str> {
    let (provider, _) = model.split_once('/').context("Invalid model")?;
    ensure!(cli_provider(provider), "Unsupported CLI provider");
    let prompt: Vec<Value> = p["prompt"]
        .as_array()
        .context("Missing prompt")?
        .clone();
    ensure!(!prompt.is_empty(), "Missing prompt");
    let session_hint = bridge_slot
        .as_ref()
        .filter(|bridge| bridge.provider == provider)
        .map(|bridge| bridge.session_id.clone())
        .or_else(|| {
            saved_hint
                .filter(|hint| hint.provider == provider)
                .map(|hint| hint.id.clone())
        });
    let result = match provider {
        cli::OPENCODE => {
            opencode_turn(sid, cwd, model, effort, bridge_slot, session_hint, skill_store, &prompt, rx).await
        }
        cli::ANTIGRAVITY => {
            antigravity_turn(sid, cwd, model, effort, bridge_slot, session_hint, skill_store, &prompt, rx).await
        }
        _ => bail!("Unsupported CLI provider"),
    }?;
    Ok(match result.as_str() {
        "cancelled" => "cancelled",
        "max_tokens" | "maxTokens" => "max_tokens",
        "max_turn_requests" | "maxTurnRequests" => "max_turn_requests",
        "refusal" => "refusal",
        _ => "end_turn",
    })
}

fn continuation_prompt() -> Vec<Value> {
    vec![json!({
        "type": "text",
        "text": "The previous attempt was interrupted mid-task by a provider usage limit, and the account has been switched. Continue the user's task from exactly where it stopped, without repeating work that was already completed. Finish the task and give the final answer."
    })]
}

async fn opencode_turn(
    sid: &str,
    cwd: &str,
    model: &str,
    effort: &str,
    slot: &mut Option<Bridge>,
    mut session_hint: Option<String>,
    skill_store: &SkillStore,
    prompt: &[Value],
    rx: &mut Input,
) -> Result<String> {
    let mut transport_retry = false;
    let mut t3_has_progress = false;
    for attempt in 0..12 {
        let route = cli::opencode_prepare_route().await?;
        let account = match route {
            cli::RouteResult::Ready(route) => route.account,
            cli::RouteResult::AllExhausted => {
                bail!(
                    "All OpenCode accounts have reached their usage limit. Wait for an account quota to reset, sign in with another account, or click Switch in Relay to try a specific account."
                );
            }
        };
        let run = match ensure_bridge(
            cli::OPENCODE,
            cwd,
            model,
            effort,
            Some(account.clone()),
            &mut session_hint,
            slot,
        )
        .await
        {
            Ok(()) => {
                let bridge = slot.as_mut().unwrap();
                let continuation;
                let next_prompt = if t3_has_progress && bridge.resumed {
                    continuation = continuation_prompt();
                    &continuation[..]
                } else {
                    prompt
                };
                run_prompt_once(bridge, sid, model, skill_store, next_prompt, rx).await
            }
            Err(e) => PromptRun {
                result: Err(e),
                had_progress: false,
            },
        };
        if run.result.is_err() && run.had_progress {
            t3_has_progress = true;
        }
        match run.result {
            Ok(reason) => {
                cli::opencode_mark_success(&account);
                return Ok(reason);
            }
            Err(e) => {
                let stderr = slot.as_ref().map(Bridge::stderr_tail).unwrap_or_default();
                let full = format!("{e:#}\n{stderr}");
                let transport = slot
                    .as_ref()
                    .is_some_and(|b| !b.alive || b.client.is_closed());
                if cli::is_usage_limit_error(&full) && attempt < 11 {
                    cli::opencode_mark_exhausted(&account);
                    if let Some(mut bridge) = slot.take() {
                        session_hint = Some(bridge.session_id.clone());
                        bridge.kill().await;
                    }
                    continue;
                }
                if transport && !transport_retry && attempt < 11 {
                    transport_retry = true;
                    if let Some(mut bridge) = slot.take() {
                        session_hint = Some(bridge.session_id.clone());
                        bridge.kill().await;
                    }
                    continue;
                }
                if cli::is_usage_limit_error(&full) {
                    bail!(
                        "OpenCode usage limit reached on {account}, and no other account is available. Wait for a quota to reset or add another OpenCode account."
                    );
                }
                if transport {
                    bail!(
                        "OpenCode ACP process stopped unexpectedly: {e:#}{}",
                        tail_suffix(&stderr)
                    );
                }
                return Err(e);
            }
        }
    }
    bail!("OpenCode could not complete the turn after trying all accounts.")
}

fn is_antigravity_auth_error(text: &str) -> bool {
    let t = text.to_ascii_lowercase();
    const NEEDLES: &[&str] = &[
        "not signed in",
        "not logged in",
        "login required",
        "authentication required",
        "unauthenticated",
        "unauthorized",
        "invalid_grant",
        "invalid credentials",
        "invalid token",
        "token expired",
        "token has expired",
        "oauth",
        "sign in",
        "re-authenticate",
        "reauth",
        "auth failed",
        "authentication failed",
        "no credentials",
        "credential expired",
        "http 401",
        "status 401",
        " 401",
    ];
    NEEDLES.iter().any(|n| t.contains(n))
}

async fn antigravity_turn(
    sid: &str,
    cwd: &str,
    model: &str,
    effort: &str,
    slot: &mut Option<Bridge>,
    mut session_hint: Option<String>,
    skill_store: &SkillStore,
    prompt: &[Value],
    rx: &mut Input,
) -> Result<String> {
    let mut auth_retry = false;
    let mut transport_retry = false;
    for attempt in 0..8 {
        let info = cli::agy_login_info()
            .await
            .map_err(|e| anyhow!("Could not check Antigravity sign-in: {e:#}"))?;
        if !info.signed_in {
            if let Some(mut bridge) = slot.take() {
                bridge.kill().await;
            }
            bail!(
                "Antigravity is not signed in. Open Relay, select Antigravity, and click Re-authenticate. Relay will sign out, open the Google sign-in page in your browser, and ask you to paste the authorization code."
            );
        }
        let account = info.email.clone().unwrap_or_default();
        let outcome = match ensure_bridge(
            cli::ANTIGRAVITY,
            cwd,
            model,
            effort,
            Some(account.clone()),
            &mut session_hint,
            slot,
        )
        .await
        {
            Ok(()) => {
                run_prompt_once(slot.as_mut().unwrap(), sid, model, skill_store, prompt, rx)
                    .await
                    .result
            }
            Err(e) => Err(e),
        };
        match outcome {
            Ok(reason) => return Ok(reason),
            Err(e) => {
                let stderr = slot.as_ref().map(Bridge::stderr_tail).unwrap_or_default();
                let full = format!("{e:#}\n{stderr}");
                let transport = slot
                    .as_ref()
                    .is_some_and(|b| !b.alive || b.client.is_closed());
                if is_antigravity_auth_error(&full) && !cli::is_usage_limit_error(&full) {
                    let status_now = cli::agy_login_info().await.ok();
                    if status_now.as_ref().is_some_and(|s| !s.signed_in) || status_now.is_none() {
                        if let Some(mut bridge) = slot.take() {
                            bridge.kill().await;
                        }
                        bail!(
                            "Antigravity sign-in expired. Open Relay, select Antigravity, and click Re-authenticate. Relay will sign out, open the Google sign-in page in your browser, and ask you to paste the authorization code."
                        );
                    }
                    if !auth_retry && attempt < 7 {
                        auth_retry = true;
                        if let Some(mut bridge) = slot.take() {
                            session_hint = Some(bridge.session_id.clone());
                            bridge.kill().await;
                        }
                        continue;
                    }
                    bail!(
                        "Antigravity rejected the sign-in. Open Relay, select Antigravity, and click Re-authenticate to sign in again."
                    );
                }
                if cli::is_usage_limit_error(&full) {
                    let summary = cli::agy_usage_summary().await.unwrap_or_default();
                    let detail = if summary.is_empty() {
                        String::new()
                    } else {
                        format!(" Current usage: {summary}.")
                    };
                    bail!(
                        "Antigravity usage limit reached.{detail} Wait for the limit to reset, or open Relay and click Re-authenticate to switch Google accounts."
                    );
                }
                if transport && !transport_retry && attempt < 7 {
                    transport_retry = true;
                    if let Some(mut bridge) = slot.take() {
                        session_hint = Some(bridge.session_id.clone());
                        bridge.kill().await;
                    }
                    continue;
                }
                if transport {
                    bail!(
                        "Antigravity ACP process stopped unexpectedly: {e:#}{}",
                        tail_suffix(&stderr)
                    );
                }
                return Err(e);
            }
        }
    }
    bail!("Antigravity could not complete the turn.")
}

static PERM_COUNTER: AtomicU64 = AtomicU64::new(1);

struct PendingPerm {
    outer_id: Value,
    child_id: Value,
    child_options: Vec<Value>,
}

fn normalize_stop_reason(reason: &str) -> String {
    match reason {
        "endTurn" => "end_turn",
        "maxTokens" => "max_tokens",
        "maxTurnRequests" => "max_turn_requests",
        "canceled" => "cancelled",
        other => other,
    }
    .to_string()
}

fn choose_child_option(options: &[Value], allow: bool) -> Value {
    let preferred: &[&str] = if allow {
        &["allow_once", "allow_always"]
    } else {
        &["reject_once", "reject_always"]
    };
    for kind in preferred {
        if let Some(option) = options
            .iter()
            .find(|o| o["kind"].as_str() == Some(*kind) && o["optionId"].is_string())
        {
            return option["optionId"].clone();
        }
    }
    let loose = options.iter().find(|o| {
        o["optionId"].is_string()
            && o["kind"].as_str().is_some_and(|kind| {
                if allow {
                    kind.starts_with("allow")
                } else {
                    kind.starts_with("reject") || kind.starts_with("deny")
                }
            })
    });
    let fallback = loose.or_else(|| if allow { options.first() } else { options.last() });
    fallback
        .and_then(|o| o["optionId"].as_str())
        .map(|s| json!(s))
        .unwrap_or_else(|| json!(if allow { "allow" } else { "deny" }))
}

fn is_usage_limit_notice(update: &Value) -> bool {
    if update["sessionUpdate"].as_str() != Some("notice") {
        return false;
    }
    let text = ["title", "description", "severity"]
        .iter()
        .filter_map(|key| update[*key].as_str())
        .collect::<Vec<_>>()
        .join(" ");
    cli::is_usage_limit_error(&text)
}

fn is_progress_update(kind: &str) -> bool {
    matches!(
        kind,
        "agent_message_chunk"
            | "agent_thought_chunk"
            | "tool_call"
            | "tool_call_update"
            | "plan"
            | "plan_update"
            | "plan_removed"
            | "subagent_update"
            | "compaction_update"
            | "compaction_summary_chunk"
            | "session_message"
            | "session_message_chunk"
    )
}

/// Forward a child ACP event to T3 Code. Returns true when the event showed
/// progress that must be preserved when switching accounts mid-turn.
async fn handle_child_event(
    client: &AcpClient,
    outer_sid: &str,
    msg: Value,
    pending: &mut Option<PendingPerm>,
    seen_tools: &mut HashSet<String>,
    cancelled: bool,
) -> bool {
    let method = msg["method"].as_str().unwrap_or("");
    let params = &msg["params"];
    if method == "session/update" {
        let up = params["update"].clone();
        let kind = up["sessionUpdate"].as_str().unwrap_or("");
        if is_usage_limit_notice(&up) {
            return false;
        }
        match kind {
            "config_option_update"
            | "current_mode_update"
            | "available_commands_update"
            | "user_message_chunk"
            | "session_info_update" => return false,
            "tool_call" | "tool_call_update" => {
                if let Some(id) = up["toolCallId"].as_str() {
                    seen_tools.insert(id.to_string());
                }
            }
            _ => {}
        }
        let progress = is_progress_update(kind);
        update(outer_sid, up);
        return progress;
    }
    if msg["id"].is_null() {
        return false;
    }
    let id = msg["id"].clone();
    if method == "session/request_permission" {
        if cancelled {
            let _ = client
                .respond(&id, json!({"outcome":{"outcome":"cancelled"}}))
                .await;
            return false;
        }
        let tool_call = params["toolCall"].clone();
        if let Some(tcid) = tool_call["toolCallId"].as_str() {
            if seen_tools.insert(tcid.to_string()) {
                let mut start = tool_call.clone();
                if start.get("sessionUpdate").is_none() {
                    start["sessionUpdate"] = json!("tool_call");
                }
                if start["status"].is_null() {
                    start["status"] = json!("pending");
                }
                update(outer_sid, start);
            }
        }
        if let Some(prev) = pending.take() {
            let _ = client
                .respond(&prev.child_id, json!({"outcome":{"outcome":"cancelled"}}))
                .await;
        }
        let outer_id = format!(
            "relay-perm-{outer_sid}-{}",
            PERM_COUNTER.fetch_add(1, Ordering::SeqCst)
        );
        let child_options = params["options"].as_array().cloned().unwrap_or_default();
        send(json!({
            "jsonrpc": "2.0",
            "id": outer_id,
            "method": "session/request_permission",
            "params": {
                "sessionId": outer_sid,
                "toolCall": tool_call,
                "options": [
                    {"optionId":"allow","name":"Allow once","kind":"allow_once"},
                    {"optionId":"deny","name":"Reject","kind":"reject_once"}
                ]
            }
        }));
        *pending = Some(PendingPerm {
            outer_id: json!(outer_id),
            child_id: id,
            child_options,
        });
        return true;
    }
    let _ = client
        .respond_error(
            &id,
            -32601,
            "This ACP client request is not supported by the Relay proxy",
        )
        .await;
    false
}

async fn handle_outer_message(
    client: &AcpClient,
    bridge_sid: &str,
    outer_sid: &str,
    msg: Value,
    pending: &mut Option<PendingPerm>,
    cancelled: &mut bool,
    cancel_at: &mut tokio::time::Instant,
) {
    let method = msg["method"].as_str();
    let id = &msg["id"];
    if let Some(method) = method {
        if method == "session/cancel" && msg["params"]["sessionId"].as_str() == Some(outer_sid) {
            if !*cancelled {
                *cancelled = true;
                *cancel_at = tokio::time::Instant::now() + Duration::from_secs(8);
                let _ = client
                    .notify("session/cancel", json!({"sessionId": bridge_sid}))
                    .await;
                if let Some(prev) = pending.take() {
                    let _ = client
                        .respond(&prev.child_id, json!({"outcome":{"outcome":"cancelled"}}))
                        .await;
                }
            }
            return;
        }
        if !id.is_null() {
            error(id, -32000, "Busy with another turn");
        }
        return;
    }
    if id.is_null() {
        return;
    }
    if let Some(prev) = pending.as_ref() {
        if prev.outer_id == *id {
            let prev = pending.take().unwrap();
            let outcome = &msg["result"]["outcome"];
            let allow = outcome["outcome"].as_str() == Some("selected")
                && outcome["optionId"].as_str() == Some("allow");
            let child_option = choose_child_option(&prev.child_options, allow);
            let _ = client
                .respond(
                    &prev.child_id,
                    json!({"outcome":{"outcome":"selected","optionId": child_option}}),
                )
                .await;
            return;
        }
    }
}

struct PromptRun {
    result: Result<String>,
    had_progress: bool,
}

async fn run_prompt_once(
    bridge: &mut Bridge,
    outer_sid: &str,
    model: &str,
    skill_store: &SkillStore,
    prompt: &[Value],
    rx: &mut Input,
) -> PromptRun {
    let default_skill = if bridge.default_skill_injected {
        None
    } else {
        skill_store.resolve_default(model).map(|(skill, _)| skill)
    };
    let (mut prepared_prompt, _) = skills::apply_to_prompt_blocks(prompt, default_skill, skill_store);
    let catalog = skill_store.catalog();
    if !catalog.is_empty() {
        prepared_prompt.insert(0, json!({"type": "text", "text": catalog}));
    }
    let params = json!({"sessionId": bridge.session_id, "prompt": prepared_prompt});
    let (request_id, mut response_rx): (u64, oneshot::Receiver<Result<Value, _>>) =
        match bridge.client.start_request("session/prompt", params).await {
            Ok(started) => started,
            Err(e) => {
                return PromptRun {
                    result: Err(e),
                    had_progress: false,
                };
            }
        };
    let mut pending: Option<PendingPerm> = None;
    let mut seen_tools = HashSet::<String>::new();
    let mut cancelled = false;
    let mut had_progress = false;
    let mut cancel_at = tokio::time::Instant::now() + Duration::from_secs(24 * 60 * 60);
    let final_result: Result<String>;
    loop {
        tokio::select! {
            response = &mut response_rx => {
                let reason = match response {
                    Ok(Ok(v)) => Ok(normalize_stop_reason(v["stopReason"].as_str().unwrap_or("end_turn"))),
                    Ok(Err(e)) => Err(anyhow::Error::new(e)),
                    Err(_) => Err(anyhow!("ACP connection closed while waiting for the prompt response")),
                };
                final_result = if cancelled { Ok("cancelled".to_string()) } else { reason };
                break;
            }
            event = bridge.events.recv() => {
                match event {
                    Some(msg) => {
                        if handle_child_event(&bridge.client, outer_sid, msg, &mut pending, &mut seen_tools, cancelled).await {
                            had_progress = true;
                        }
                    }
                    None => {
                        bridge.alive = false;
                        final_result = if cancelled {
                            Ok("cancelled".to_string())
                        } else {
                            Err(anyhow!("ACP process exited unexpectedly while running the turn"))
                        };
                        break;
                    }
                }
            }
            outer = rx.recv() => {
                match outer {
                    Some(v) => {
                        handle_outer_message(&bridge.client, &bridge.session_id, outer_sid, v, &mut pending, &mut cancelled, &mut cancel_at).await;
                    }
                    None => {
                        bridge.client.kill().await;
                        bridge.alive = false;
                        final_result = Ok("cancelled".to_string());
                        break;
                    }
                }
            }
            _ = tokio::time::sleep_until(cancel_at) => {
                if cancelled {
                    if let Some(prev) = pending.take() {
                        let _ = bridge.client.respond(&prev.child_id, json!({"outcome":{"outcome":"cancelled"}})).await;
                    }
                    bridge.client.kill().await;
                    bridge.alive = false;
                    final_result = Ok("cancelled".to_string());
                    break;
                }
            }
        }
    }
    bridge.client.cancel_pending(request_id);
    if let Some(prev) = pending.take() {
        let _ = bridge
            .client
            .respond(&prev.child_id, json!({"outcome":{"outcome":"cancelled"}}))
            .await;
    }
    if final_result.is_ok() {
        bridge.default_skill_injected = true;
    } else if bridge.client.is_closed() {
        bridge.alive = false;
    }
    PromptRun {
        result: final_result,
        had_progress,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_child_stop_reasons() {
        assert_eq!(normalize_stop_reason("endTurn"), "end_turn");
        assert_eq!(normalize_stop_reason("maxTokens"), "max_tokens");
        assert_eq!(normalize_stop_reason("maxTurnRequests"), "max_turn_requests");
        assert_eq!(normalize_stop_reason("canceled"), "cancelled");
        assert_eq!(normalize_stop_reason("refusal"), "refusal");
    }

    #[test]
    fn filters_usage_limit_notices_and_tracks_progress() {
        let limit_notice = json!({
            "sessionUpdate": "notice",
            "severity": "error",
            "title": "Free usage limit reached",
            "description": "Subscribe to keep going"
        });
        assert!(is_usage_limit_notice(&limit_notice));

        let ordinary_notice = json!({
            "sessionUpdate": "notice",
            "severity": "info",
            "title": "Session compacted"
        });
        assert!(!is_usage_limit_notice(&ordinary_notice));
        assert!(!is_usage_limit_notice(&json!({
            "sessionUpdate": "agent_message_chunk",
            "content": {"type": "text", "text": "usage limit"}
        })));

        assert!(is_progress_update("agent_message_chunk"));
        assert!(is_progress_update("tool_call"));
        assert!(is_progress_update("tool_call_update"));
        assert!(!is_progress_update("usage_update"));
        assert!(!is_progress_update("notice"));
        assert!(!is_progress_update("available_commands_update"));
    }

    #[test]
    fn continuation_prompt_is_text_only() {
        let prompt = continuation_prompt();
        assert_eq!(prompt.len(), 1);
        assert_eq!(prompt[0]["type"], "text");
        assert!(
            prompt[0]["text"]
                .as_str()
                .is_some_and(|text| text.contains("Continue"))
        );
    }

    #[test]
    fn maps_permission_choices_to_child_options() {
        let options = vec![
            json!({"optionId": "reject-once", "kind": "reject_once"}),
            json!({"optionId": "allow-always", "kind": "allow_always"}),
            json!({"optionId": "allow-once", "kind": "allow_once"}),
            json!({"optionId": "reject-always", "kind": "reject_always"}),
        ];
        assert_eq!(choose_child_option(&options, true), json!("allow-once"));
        assert_eq!(choose_child_option(&options, false), json!("reject-once"));

        let custom = vec![
            json!({"optionId": "nope", "kind": "reject_custom"}),
            json!({"optionId": "yes", "kind": "allow_custom"}),
        ];
        assert_eq!(choose_child_option(&custom, true), json!("yes"));
        assert_eq!(choose_child_option(&custom, false), json!("nope"));

        assert_eq!(choose_child_option(&[], true), json!("allow"));
        assert_eq!(choose_child_option(&[], false), json!("deny"));
    }
}
