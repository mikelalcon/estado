//! Unified HTTP/SSE auth & agent lifecycle commands (`login`, `logout`, `servers`,
//! `auth status`, `join`, `leave`, `heartbeat`, `next`, `wait`) — zero SQLite, zero `curl`.

use crate::session::{
    CliError, CliResult, EXIT_REVOKED, EnrollParams, GlobalOpts, acquire_work_auth,
    enroll_agent_session, find_agent_session, hostname_hint, list_project_sessions,
    new_idempotency_key, poll_device_code, remove_all_sessions_for_server, remove_session_file,
    resolve_project, server_store, try_open_browser, url_encode_query,
};
use estado_client::v2::{
    DEFAULT_SSE_READ_TIMEOUT, SseItem, V2Client, V2ClientError, V2ServerEntry, V2Transport,
    parse_pair_login_url,
};
use estado_core::clock;
use estado_core::identity::PresenceState;
use estado_core::project;
use serde_json::{Value, json};
use std::io::IsTerminal;
use std::time::{Duration, Instant};

const DEFAULT_LOCAL_SERVER_URL: &str = "http://127.0.0.1:7421";
const BACKOFF_MS: &[u64] = &[250, 500, 1_000, 2_000, 5_000, 10_000];
/// Cap for the one-line answer in a `question.answered` wakeup (#150).
const WAKEUP_ANSWER_MAX_CHARS: usize = 280;

pub fn parse_presence_state(raw: &str) -> CliResult<PresenceState> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "listening" | "online" => Ok(PresenceState::Listening),
        "active" | "working" => Ok(PresenceState::Active),
        "awaiting_approval" | "approval" => Ok(PresenceState::AwaitingApproval),
        "pull_only" | "pull" => Ok(PresenceState::PullOnly),
        "offline" => Ok(PresenceState::Offline),
        other => Err(CliError::msg(format!(
            "invalid presence state {other:?}: expected listening, active, awaiting_approval, pull_only, or offline"
        ))),
    }
}

fn default_alias_for_url(raw_url: &str) -> String {
    let trimmed = raw_url.trim().trim_end_matches('/');
    if trimmed == DEFAULT_LOCAL_SERVER_URL
        || trimmed.starts_with("http://127.0.0.1")
        || trimmed.starts_with("http://localhost")
        || trimmed.starts_with("http://[::1]")
    {
        return "local".to_string();
    }
    let without_scheme = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
        .unwrap_or(trimmed);
    let authority = without_scheme.split('/').next().unwrap_or(without_scheme);
    let host = authority.split(':').next().unwrap_or(authority);
    let slug = project::slugify(host);
    if slug.is_empty() {
        "remote".to_string()
    } else {
        slug
    }
}

// ---------------------------------------------------------------------------
// Auth & Server Commands (`login`, `logout`, `servers`, `auth status`)
// ---------------------------------------------------------------------------

pub fn cmd_login(
    server_url: Option<String>,
    name: Option<String>,
    allow_insecure_http: bool,
    no_browser: bool,
) -> CliResult<()> {
    let raw_target = server_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_LOCAL_SERVER_URL);

    let (resolved_url, tls_fp, pair_name) =
        if let Some((url, fp, pname)) = parse_pair_login_url(raw_target)? {
            (url, Some(fp), pname)
        } else {
            (raw_target.to_string(), None, None)
        };

    let client = V2Client::new(&resolved_url, tls_fp.as_deref(), allow_insecure_http)?;
    let canonical_url = client.canonical_url();
    let alias = name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .or(pair_name)
        .unwrap_or_else(|| default_alias_for_url(&canonical_url));

    let (_, start) = client.request_json(
        "POST",
        "/v1/auth/device/start",
        None,
        Some(&json!({
            "grant_kind": "agent_spawner",
            "client_name": hostname_hint(),
        })),
        None,
    )?;

    let device_code = start["device_code"]
        .as_str()
        .ok_or_else(|| CliError::msg("server /auth/device/start missing device_code"))?
        .to_string();
    let user_code = start["user_code"]
        .as_str()
        .ok_or_else(|| CliError::msg("server /auth/device/start missing user_code"))?
        .to_string();
    let verification_uri = start["verification_uri"]
        .as_str()
        .map(String::from)
        .unwrap_or_else(|| format!("{canonical_url}/device"));
    let interval_secs = start["interval"].as_u64().unwrap_or(5).clamp(1, 30);
    let expires_in = start["expires_in"].as_u64().unwrap_or(600);

    let verify_url = format!("{verification_uri}?code={}", url_encode_query(&user_code));
    println!("Authorize this machine in your browser: {verify_url}");
    println!("Verification code: {user_code}");
    if !no_browser && std::io::stdin().is_terminal() {
        try_open_browser(&verify_url);
    }

    let approved = poll_device_code(&client, &device_code, interval_secs, expires_in)?;
    let enroll_token = approved["token"]
        .as_str()
        .ok_or_else(|| CliError::msg("server /auth/device/poll missing token"))?
        .to_string();
    let owner_handle = approved
        .pointer("/principal/handle")
        .and_then(Value::as_str)
        .unwrap_or("owner")
        .to_string();
    let credential_id = approved
        .pointer("/credential/id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();

    let entry = V2ServerEntry {
        name: alias.clone(),
        server_url: canonical_url.clone(),
        tls_fingerprint: tls_fp,
        allow_insecure_http,
        owner_handle: owner_handle.clone(),
        enroll_token,
        credential_id,
    };

    server_store()?.update(|cfg| {
        cfg.upsert(entry, true);
    })?;

    println!(
        "Logged in to {alias} ({canonical_url}) as @{owner_handle} (Machine Agent Spawner est_e_)"
    );
    println!();
    println!("Next steps:");
    println!(
        "  1. Run `estado install` once so Agy, Claude Code, and Codex know the `estado` skill."
    );
    println!(
        "  2. Tell any agent (from any folder): \"join estado project <slug> as <worker|coordinator|reviewer|analyst>\""
    );
    println!("     (or set ESTADO_AUTO_JOIN=1 to auto-join on session start).");
    Ok(())
}

pub fn cmd_logout(alias: Option<String>) -> CliResult<()> {
    let store = server_store()?;
    let cfg = store.load()?;
    let target_name = match alias.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(a) => a.to_string(),
        None => cfg
            .default_entry()
            .map(|e| e.name.clone())
            .ok_or_else(|| CliError::msg("not logged in to any server"))?,
    };
    let entry = cfg
        .get_by_alias_or_url(&target_name)
        .cloned()
        .ok_or_else(|| {
            CliError::msg(format!("server {target_name:?} not found in servers.json"))
        })?;

    // Best-effort server-side revocation (cascade-revokes all child est_a_ sessions).
    if let Ok(client) = V2Client::from_entry(&entry) {
        let mut revoked = false;
        if !entry.credential_id.is_empty() {
            let path = format!("/v1/credentials/{}", entry.credential_id);
            if client
                .request_json("DELETE", &path, Some(&entry.enroll_token), None, None)
                .is_ok()
            {
                revoked = true;
            }
        }
        if !revoked {
            let _ = client.request_json(
                "POST",
                "/v1/auth/logout",
                Some(&entry.enroll_token),
                None,
                None,
            );
        }
    }

    store.update(|c| {
        c.remove(&entry.name);
    })?;
    remove_all_sessions_for_server(&entry.server_url);

    println!("Logged out from {} ({})", entry.name, entry.server_url);
    Ok(())
}

pub fn cmd_servers() -> CliResult<()> {
    let cfg = server_store()?.load()?;
    if cfg.servers.is_empty() {
        println!("No servers configured. Run `estado login` to sign in.");
        return Ok(());
    }
    let default_name = cfg.default_server.as_deref();
    for (alias, entry) in &cfg.servers {
        let star = if default_name == Some(alias.as_str()) {
            "*"
        } else {
            " "
        };
        let transport = match V2Client::from_entry(entry).map(|c| c.transport().clone()) {
            Ok(V2Transport::WebPkiHttps) => "https",
            Ok(V2Transport::PinnedTls { .. }) => "pinned-tls",
            Ok(V2Transport::LoopbackHttp) if entry.allow_insecure_http => "insecure-http",
            Ok(V2Transport::LoopbackHttp) => "loopback-http",
            Err(_) => "invalid",
        };
        println!(
            "{star} {alias:<14} {}  @{}  [{transport}]",
            entry.server_url, entry.owner_handle
        );
    }
    Ok(())
}

pub fn cmd_auth_status(opts: &GlobalOpts) -> CliResult<()> {
    let cfg = server_store()?.load()?;
    if let Some(entry) = cfg.default_entry() {
        println!(
            "Server:   {} ({}) [owner: @{}, cred: {}]",
            entry.name, entry.server_url, entry.owner_handle, entry.credential_id
        );
    } else if std::env::var("ESTADO_AGENT_TOKEN").is_ok_and(|v| !v.trim().is_empty()) {
        println!("Server:   container mode (ESTADO_AGENT_TOKEN)");
    } else {
        println!("Server:   not logged in (run `estado login`)");
        return Ok(());
    }

    match resolve_project(opts) {
        Ok(proj) => {
            println!(
                "Project:  {} ({}) [{}]",
                proj.name, proj.slug, proj.project_id
            );
            match find_agent_session(&proj, opts, None) {
                Ok(Some((_, sess))) => {
                    println!(
                        "Session:  @{} (key={}, tool={}, delivery={:?}, cred={})",
                        sess.handle,
                        sess.session_key,
                        sess.tool,
                        sess.delivery_mode,
                        sess.credential_id
                    );
                }
                Ok(None) => {
                    let all = list_project_sessions(&proj.server.server_url, &proj.project_id);
                    if all.is_empty() {
                        println!("Session:  none (run `estado join` or use auto-join)");
                    } else {
                        println!(
                            "Session:  none matched current key ({} active in project)",
                            all.len()
                        );
                    }
                }
                Err(e) => {
                    println!("Session:  {}", e.message);
                }
            }
        }
        Err(_) => {
            println!("Project:  (none in current directory)");
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Agent Lifecycle & Runtime Verbs (`join`, `leave`, `heartbeat`, `next`, `wait`)
// ---------------------------------------------------------------------------

pub struct JoinArgs {
    pub tool: Option<String>,
    pub slug: Option<String>,
    pub role: String,
    pub pool: String,
    pub delivery: Option<String>,
    pub max_concurrent: u32,
    pub json: bool,
}

pub fn cmd_join(opts: &GlobalOpts, args: JoinArgs) -> CliResult<()> {
    let resolved = resolve_project(opts)?;
    let (_, sess, resp) = enroll_agent_session(
        &resolved,
        opts,
        EnrollParams {
            tool: args.tool,
            slug: args.slug,
            role: args.role,
            pool: args.pool,
            delivery: args.delivery,
            max_concurrent: args.max_concurrent,
        },
    )?;
    tracing::debug!(
        project_id = %resolved.project_id,
        handle = %sess.handle,
        tool = %sess.tool,
        delivery_mode = ?sess.delivery_mode,
        session_key = %sess.session_key,
        "agent joined project"
    );

    if args.json {
        // Redact raw token from stdout JSON to keep secrets out of agent transcripts!
        let mut safe_resp = resp;
        if let Some(obj) = safe_resp.as_object_mut() {
            obj.remove("token");
            obj.insert("session_key".into(), json!(sess.session_key));
        }
        println!(
            "{}",
            serde_json::to_string_pretty(&safe_resp).map_err(|e| CliError::msg(e.to_string()))?
        );
    } else {
        let role = resp
            .pointer("/agent/role_profile")
            .and_then(Value::as_str)
            .unwrap_or("worker");
        let pool = resp
            .pointer("/agent/pool_mode")
            .and_then(Value::as_str)
            .unwrap_or("owner_pool");
        let is_coord = resp
            .pointer("/agent/is_coordinator")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let coord_tag = if is_coord { " [coordinator]" } else { "" };
        println!(
            "Joined '{}' as @{}{coord_tag} ({role}, {pool}, {:?}, session={}) — online",
            resolved.name, sess.handle, sess.delivery_mode, sess.session_key
        );
        let proj_flag = if opts.project.is_some() {
            format!(" --project {}", resolved.slug)
        } else {
            String::new()
        };
        let srv_flag = match opts.server.as_deref() {
            Some(s) => format!(" --server {s}"),
            None => String::new(),
        };
        let as_flag = format!(" --as {}", sess.handle);
        // Surface any pending inbox items queued for this agent immediately on join/rejoin.
        let inbox_path = format!(
            "/v1/inbox?project_id={}",
            url_encode_query(&resolved.project_id)
        );
        if let Ok((_, inbox_resp)) = resolved.server.client.request_json(
            "GET",
            &inbox_path,
            Some(&sess.agent_token),
            None,
            None,
        ) {
            let pending = collect_inbox_items(&inbox_resp);
            if !pending.is_empty() {
                println!("Pending inbox ({}):", pending.len());
                for line in format_inbox_items_batch(&pending, &proj_flag, &as_flag) {
                    println!("  {line}");
                }
            }
        }
        println!(
            "Next: estado{srv_flag}{proj_flag} wait --as {}  (or `estado{srv_flag}{proj_flag} next --as {}`)",
            sess.handle, sess.handle
        );
    }
    Ok(())
}

pub fn cmd_leave(opts: &GlobalOpts, handle: Option<&str>) -> CliResult<()> {
    let resolved = resolve_project(opts)?;
    let (sess_path, sess) = find_agent_session(&resolved, opts, handle)?.ok_or_else(|| {
        CliError::msg(format!(
            "no active agent session found for '{}' — pass a handle or run `estado join` first",
            resolved.name
        ))
    })?;

    let path = format!(
        "/v1/projects/{}/agents/{}/leave",
        resolved.project_id, sess.principal_id
    );
    match resolved.server.client.request_json(
        "POST",
        &path,
        Some(&sess.agent_token),
        None,
        Some(&new_idempotency_key()),
    ) {
        Ok(_) => {
            tracing::debug!(
                project_id = %resolved.project_id,
                handle = %sess.handle,
                "agent left project"
            );
        }
        Err(V2ClientError::AuthRejected { status, .. }) => {
            tracing::warn!(
                project_id = %resolved.project_id,
                handle = %sess.handle,
                status,
                "agent leave rejected by server; removing local session"
            );
            // Already revoked/expired on server — still remove local session file cleanly.
        }
        Err(e) => {
            tracing::warn!(
                project_id = %resolved.project_id,
                handle = %sess.handle,
                error = %e,
                "agent leave request failed"
            );
            return Err(e.into());
        }
    }
    remove_session_file(&sess_path);
    println!("Left '{}' (@{} offline)", resolved.name, sess.handle);
    Ok(())
}

pub struct HeartbeatArgs {
    pub state: String,
    pub short_quota: Option<u8>,
    pub long_quota: Option<u8>,
    pub approval: Option<String>,
}

pub fn cmd_heartbeat(opts: &GlobalOpts, args: HeartbeatArgs) -> CliResult<()> {
    let presence = parse_presence_state(&args.state)?;
    let resolved = resolve_project(opts)?;
    let auth = acquire_work_auth(&resolved, opts, "heartbeat")?;
    let now_ms = clock::now_ms();
    let delivery_mode = auth.session.as_ref().map(|s| s.delivery_mode);

    let mut payload = json!({
        "presence_state": presence,
        "short_term_pct": args.short_quota,
        "long_term_pct": args.long_quota,
        "approval_summary": args.approval,
        "approval_since_ms": args.approval.as_ref().map(|_| now_ms),
        "approval_source": args.approval.as_ref().map(|_| "cli"),
    });
    if let Some(dm) = delivery_mode {
        payload["delivery_mode"] = json!(dm);
    }

    let path = format!("/v1/projects/{}/agents/me/telemetry", resolved.project_id);
    if let Err(err) =
        resolved
            .server
            .client
            .request_json("PUT", &path, Some(&auth.token), Some(&payload), None)
    {
        if err.is_auth_rejected()
            && let Some(ref sp) = auth.session_path
        {
            remove_session_file(sp);
        }
        return Err(err.into());
    }

    let who = auth
        .session
        .as_ref()
        .map(|s| format!("@{}", s.handle))
        .unwrap_or_else(|| "agent".into());
    println!("Heartbeat recorded for {who} ({presence:?})");
    Ok(())
}

pub fn cmd_next(opts: &GlobalOpts, ttl_secs: i64, json_out: bool) -> CliResult<()> {
    let resolved = resolve_project(opts)?;
    let auth = acquire_work_auth(&resolved, opts, "next")?;
    let path = format!("/v1/projects/{}/tasks/next", resolved.project_id);
    let (_, resp) = match resolved.server.client.request_json(
        "POST",
        &path,
        Some(&auth.token),
        Some(&json!({ "lease_ttl_secs": ttl_secs })),
        Some(&new_idempotency_key()),
    ) {
        Ok(ok) => ok,
        Err(err) => {
            if err.is_auth_rejected()
                && let Some(ref sp) = auth.session_path
            {
                remove_session_file(sp);
            }
            return Err(err.into());
        }
    };

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&resp).map_err(|e| CliError::msg(e.to_string()))?
        );
        return Ok(());
    }

    if resp.get("claimed").and_then(Value::as_bool) == Some(true) {
        let code = resp
            .pointer("/task/code")
            .and_then(Value::as_str)
            .unwrap_or("?");
        let title = resp
            .pointer("/task/title")
            .and_then(Value::as_str)
            .unwrap_or("");
        let task_id = resp.pointer("/task/id").and_then(Value::as_str);
        println!("Claimed #{code}: {title}");

        if let Some(tid) = task_id
            && let Ok((_, cap)) = resolved.server.client.request_json(
                "GET",
                &format!("/v1/projects/{}/capsules/task/{tid}", resolved.project_id),
                Some(&auth.token),
                None,
                None,
            )
            && !cap.is_null()
        {
            if let Some(goal) = cap["goal"].as_str().filter(|s| !s.is_empty()) {
                println!("  GOAL: {goal}");
            }
            if let Some(branch) = cap["branch"].as_str().filter(|s| !s.is_empty()) {
                println!("  BRANCH: {branch}");
            }
            if let Some(note) = cap["checkpoint_note"].as_str().filter(|s| !s.is_empty()) {
                println!("  CHECKPOINT: {note}");
            }
        }
    } else {
        let reason = resp
            .get("reason")
            .and_then(Value::as_str)
            .unwrap_or("no_eligible_tasks");
        println!("No eligible tasks ({reason})");
    }
    Ok(())
}

fn collect_inbox_items(resp: &Value) -> Vec<&Value> {
    let mut items: Vec<&Value> = Vec::new();
    for key in ["blocking", "ready_fyi", "background"] {
        if let Some(arr) = resp.get(key).and_then(Value::as_array) {
            items.extend(arr.iter());
        }
    }
    items.sort_by_key(|i| i["created_at_ms"].as_i64().unwrap_or(0));
    items
}

fn format_entity_context_line(item: &Value) -> Option<String> {
    let ctx = item.pointer("/payload/entity_context")?;
    if ctx.is_null() {
        return None;
    }
    let kind = ctx["kind"].as_str()?;
    let code = ctx["code"].as_str().unwrap_or("");
    let title = ctx["title"].as_str().unwrap_or("");
    match kind {
        "question" => {
            let state = ctx["state"].as_str().unwrap_or("open");
            let mut line = format!("  Context: {code} ({state}): \"{title}\"");
            if let Some(ans) = ctx["answer_summary"]
                .as_str()
                .filter(|s| !s.trim().is_empty())
            {
                line.push_str(&format!(" — Answer: {ans}"));
            } else if let Some(why) = ctx["why"].as_str().filter(|s| !s.trim().is_empty()) {
                line.push_str(&format!(" — Why: {why}"));
            }
            Some(line)
        }
        "task" => {
            let status = ctx["status"].as_str().unwrap_or("");
            let mut line = format!("  Context: Task #{code} ({status}): \"{title}\"");
            if let Some(msg) = ctx["status_msg"].as_str().filter(|s| !s.trim().is_empty()) {
                line.push_str(&format!(" — Status: {msg}"));
            }
            Some(line)
        }
        "decision" => {
            let status = ctx["status"].as_str().unwrap_or("");
            Some(format!("  Context: {code} ({status}): \"{title}\""))
        }
        _ => None,
    }
}

fn format_recent_messages_block(
    item: &Value,
    skip_ids: &std::collections::HashSet<&str>,
) -> Option<String> {
    let arr = item
        .pointer("/payload/recent_messages")
        .and_then(Value::as_array)?;
    let mut lines: Vec<String> = Vec::new();
    for msg in arr {
        if let Some(mid) = msg["message_id"].as_str()
            && skip_ids.contains(mid)
        {
            continue;
        }
        let body = msg["body"].as_str().unwrap_or("").trim();
        if body.is_empty() {
            continue;
        }
        let author = msg["author_handle"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(|h| format!("@{h}: "))
            .unwrap_or_default();
        lines.push(format!("    {author}{body}"));
    }
    if lines.is_empty() {
        return None;
    }
    Some(format!("  Recent thread history:\n{}", lines.join("\n")))
}

fn format_inbox_item_line_with_history(
    item: &Value,
    project_flag: &str,
    as_flag: &str,
    include_history: bool,
    batch_msg_ids: &std::collections::HashSet<&str>,
) -> String {
    let tier = item["tier"].as_str().unwrap_or("fyi");
    let kind = item["kind"].as_str().unwrap_or("event");
    let id = item["id"].as_str().unwrap_or("");
    let thread_id = item
        .pointer("/payload/thread_id")
        .or_else(|| item.get("thread_id"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());

    match kind {
        "agent.role_changed" => {
            let old_role = item
                .pointer("/payload/old_role")
                .and_then(Value::as_str)
                .unwrap_or("?");
            let new_role = item
                .pointer("/payload/new_role")
                .and_then(Value::as_str)
                .unwrap_or("?");
            let by = item
                .pointer("/payload/changed_by")
                .and_then(Value::as_str)
                .map(|h| format!(" by @{h}"))
                .unwrap_or_default();
            let coord_note = if item
                .pointer("/payload/is_coordinator")
                .and_then(Value::as_bool)
                .unwrap_or(false)
            {
                " You are also the project coordinator."
            } else {
                ""
            };
            return format!(
                "[{tier}] {kind} ({id}): Your role changed from {old_role} to {new_role}{by} (active immediately, no rejoin needed).{coord_note}"
            );
        }
        "coordinator.takeover" => {
            let by = item
                .pointer("/payload/changed_by")
                .and_then(Value::as_str)
                .map(|h| format!(" by @{h}"))
                .unwrap_or_default();
            let note = item
                .pointer("/payload/handoff_note")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .map(|n| format!(" Note: {n}"))
                .unwrap_or_default();
            return format!(
                "[{tier}] {kind} ({id}): You were promoted to project coordinator{by} (active immediately, no rejoin needed).{note}"
            );
        }
        "coordinator.step_down" => {
            let new_h = item
                .pointer("/payload/new_coordinator_handle")
                .and_then(Value::as_str)
                .map(|h| format!(" to @{h}"))
                .unwrap_or_default();
            let note = item
                .pointer("/payload/handoff_note")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .map(|n| format!(" Note: {n}"))
                .unwrap_or_default();
            return format!("[{tier}] {kind} ({id}): Coordinator role handed off{new_h}.{note}");
        }
        "question.answered" => {
            let code = item
                .pointer("/payload/code")
                .and_then(Value::as_str)
                .unwrap_or("Q?");
            let title = item
                .pointer("/payload/title")
                .and_then(Value::as_str)
                .unwrap_or("");
            // One line, whitespace collapsed and capped; `estado question` shows it in full.
            let answer = item
                .pointer("/payload/answer_summary")
                .and_then(Value::as_str)
                .map(|a| crate::hook::truncate_summary(a, WAKEUP_ANSWER_MAX_CHARS))
                .filter(|a| !a.is_empty())
                .unwrap_or_else(|| "(not in wakeup; see details)".to_string());
            let by = item
                .pointer("/payload/answered_by_handle")
                .and_then(Value::as_str)
                .map(|h| format!(" by @{h}"))
                .unwrap_or_default();
            let mut out =
                format!("[{tier}] {kind} {code} \"{title}\" ({id}):\n  Answer{by}: {answer}");
            if include_history && let Some(hist) = format_recent_messages_block(item, batch_msg_ids)
            {
                out.push('\n');
                out.push_str(&hist);
            }
            if let Some(tid) = thread_id {
                out.push_str(&format!(
                    "\n  Reply with: estado{project_flag}{as_flag} reply {tid} \"<your reply>\""
                ));
            }
            out.push_str(&format!(
                "\n  Details: estado{project_flag}{as_flag} question {code}"
            ));
            return out;
        }
        _ => {}
    }

    let summary = item
        .pointer("/payload/body")
        .or_else(|| item.pointer("/payload/answer_summary"))
        .or_else(|| item.pointer("/payload/title"))
        .or_else(|| item.pointer("/payload/summary"))
        .and_then(Value::as_str)
        .unwrap_or("");

    if let Some(tid) = thread_id {
        let room = item
            .pointer("/payload/room_slug")
            .and_then(Value::as_str)
            .map(|s| format!(" in #{s}"))
            .unwrap_or_default();
        let title = item
            .pointer("/payload/thread_title")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(|t| format!(" \"{t}\""))
            .unwrap_or_default();
        let author = item
            .pointer("/payload/author_handle")
            .and_then(Value::as_str)
            .map(|h| format!("@{h}: "))
            .unwrap_or_default();
        let mut out = format!("[{tier}] {kind}{room}{title} (thread={tid}, {id}):");
        if include_history {
            if let Some(ctx) = format_entity_context_line(item) {
                out.push('\n');
                out.push_str(&ctx);
            }
            if let Some(hist) = format_recent_messages_block(item, batch_msg_ids) {
                out.push('\n');
                out.push_str(&hist);
            }
        }
        out.push_str(&format!(
            "\n  {author}{summary}\n  Reply with: estado{project_flag}{as_flag} reply {tid} \"<your reply>\"\n  Full history: estado{project_flag}{as_flag} thread {tid}"
        ));
        return out;
    }

    if summary.is_empty() {
        format!("[{tier}] {kind} ({id})")
    } else {
        format!("[{tier}] {kind} ({id}): {summary}")
    }
}

#[cfg(test)]
fn format_inbox_item_line(item: &Value, project_flag: &str, as_flag: &str) -> String {
    let empty = std::collections::HashSet::new();
    format_inbox_item_line_with_history(item, project_flag, as_flag, true, &empty)
}

fn format_inbox_items_batch(items: &[&Value], project_flag: &str, as_flag: &str) -> Vec<String> {
    let batch_msg_ids: std::collections::HashSet<&str> = items
        .iter()
        .filter_map(|i| {
            i.pointer("/payload/message_id")
                .or_else(|| i.get("message_id"))
                .and_then(Value::as_str)
        })
        .collect();
    let mut seen_history_threads: std::collections::HashSet<String> =
        std::collections::HashSet::new();
    items
        .iter()
        .map(|item| {
            let tid = item
                .pointer("/payload/thread_id")
                .or_else(|| item.get("thread_id"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty());
            let include_history = match tid {
                Some(t) => seen_history_threads.insert(t.to_string()),
                None => true,
            };
            format_inbox_item_line_with_history(
                item,
                project_flag,
                as_flag,
                include_history,
                &batch_msg_ids,
            )
        })
        .collect()
}

fn emit_wait_items(
    items: &[Value],
    project_flag: &str,
    as_flag: &str,
    json_out: bool,
) -> CliResult<()> {
    if json_out {
        let out = if items.len() == 1 {
            serde_json::to_string_pretty(&items[0])
        } else {
            serde_json::to_string_pretty(&items)
        }
        .map_err(|e| CliError::msg(e.to_string()))?;
        println!("{out}");
    } else {
        let refs: Vec<&Value> = items.iter().collect();
        for line in format_inbox_items_batch(&refs, project_flag, as_flag) {
            println!("{line}");
        }
    }
    Ok(())
}

pub fn cmd_inbox(opts: &GlobalOpts, json_out: bool) -> CliResult<()> {
    cmd_wait(opts, None, true, json_out)
}

fn backoff_with_jitter(idx: usize) -> Duration {
    let base = BACKOFF_MS[idx.min(BACKOFF_MS.len() - 1)];
    let jitter_pct = (clock::now_ms().unsigned_abs() % 26) as u64; // 0..25%
    Duration::from_millis(base + (base * jitter_pct) / 100)
}

pub fn cmd_wait(
    opts: &GlobalOpts,
    timeout_secs: Option<u64>,
    once: bool,
    json_out: bool,
) -> CliResult<()> {
    let resolved = resolve_project(opts)?;
    let auth = acquire_work_auth(&resolved, opts, "wait")?;

    let project_flag = if opts.project.is_some() {
        format!(" --project {}", resolved.slug)
    } else {
        String::new()
    };
    let as_flag = auth
        .session
        .as_ref()
        .map(|s| format!(" --as {}", s.handle))
        .unwrap_or_default();

    if once {
        let path = format!(
            "/v1/inbox?project_id={}",
            url_encode_query(&resolved.project_id)
        );
        let (_, resp) = match resolved.server.client.request_json(
            "GET",
            &path,
            Some(&auth.token),
            None,
            None,
        ) {
            Ok(ok) => ok,
            Err(V2ClientError::AuthRejected {
                status, message, ..
            }) => {
                tracing::warn!(
                    project_id = %resolved.project_id,
                    status,
                    "wait --once credential rejected; cleared local session"
                );
                if let Some(ref sp) = auth.session_path {
                    remove_session_file(sp);
                }
                return Err(CliError::with_code(
                    EXIT_REVOKED,
                    format!(
                        "agent credential rejected (HTTP {status}: {message}); cleared local session"
                    ),
                ));
            }
            Err(e) => {
                tracing::warn!(
                    project_id = %resolved.project_id,
                    error = %e,
                    "wait --once inbox request failed"
                );
                return Err(e.into());
            }
        };

        if json_out {
            tracing::debug!(
                project_id = %resolved.project_id,
                "wait --once returned JSON inbox"
            );
            println!(
                "{}",
                serde_json::to_string_pretty(&resp).map_err(|e| CliError::msg(e.to_string()))?
            );
            return Ok(());
        }

        let items = collect_inbox_items(&resp);
        tracing::debug!(
            project_id = %resolved.project_id,
            count = items.len(),
            "wait --once completed"
        );
        if items.is_empty() {
            println!("No pending inbox items");
        } else {
            for line in format_inbox_items_batch(&items, &project_flag, &as_flag) {
                println!("{line}");
            }
        }
        return Ok(());
    }

    let deadline = timeout_secs.map(|s| Instant::now() + Duration::from_secs(s));
    let stream_path = format!(
        "/v1/projects/{}/agents/me/stream?undelivered_only=true",
        resolved.project_id
    );
    let mut last_event_id: Option<String> = None;
    let mut backoff_idx: usize = 0;

    loop {
        if let Some(dl) = deadline
            && Instant::now() >= dl
        {
            if json_out {
                println!(r#"{{"timed_out":true}}"#);
            } else {
                println!("Timed out waiting for inbox events");
            }
            return Ok(());
        }

        let read_timeout = match deadline {
            Some(dl) => {
                let rem = dl.saturating_duration_since(Instant::now());
                rem.min(DEFAULT_SSE_READ_TIMEOUT)
                    .max(Duration::from_millis(200))
            }
            None => DEFAULT_SSE_READ_TIMEOUT,
        };

        let mut stream = match resolved.server.client.stream_sse_with_timeout(
            &stream_path,
            Some(&auth.token),
            last_event_id.as_deref(),
            read_timeout,
        ) {
            Ok(s) => {
                tracing::debug!(
                    project_id = %resolved.project_id,
                    handle = auth.session.as_ref().map(|s| s.handle.as_str()),
                    reconnected = backoff_idx > 0,
                    has_last_event_id = last_event_id.is_some(),
                    "wait SSE stream connected"
                );
                backoff_idx = 0;
                s
            }
            Err(V2ClientError::AuthRejected {
                status, message, ..
            }) => {
                tracing::warn!(
                    project_id = %resolved.project_id,
                    status,
                    "wait SSE credential rejected; cleared local session"
                );
                if let Some(ref sp) = auth.session_path {
                    remove_session_file(sp);
                }
                return Err(CliError::with_code(
                    EXIT_REVOKED,
                    format!(
                        "agent credential rejected (HTTP {status}: {message}); cleared local session"
                    ),
                ));
            }
            Err(V2ClientError::Transport(err)) => {
                tracing::warn!(
                    project_id = %resolved.project_id,
                    backoff_idx,
                    error = %err,
                    "wait SSE connect transport error; backing off"
                );
                sleep_backoff_capped(backoff_idx, deadline);
                backoff_idx = (backoff_idx + 1).min(BACKOFF_MS.len() - 1);
                continue;
            }
            Err(V2ClientError::HttpStatus { status, .. }) if status >= 500 => {
                tracing::warn!(
                    project_id = %resolved.project_id,
                    status,
                    backoff_idx,
                    "wait SSE connect server error; backing off"
                );
                sleep_backoff_capped(backoff_idx, deadline);
                backoff_idx = (backoff_idx + 1).min(BACKOFF_MS.len() - 1);
                continue;
            }
            Err(e) => {
                tracing::warn!(
                    project_id = %resolved.project_id,
                    error = %e,
                    "wait SSE connect fatal error"
                );
                return Err(e.into());
            }
        };

        let mut last_activity = Instant::now();
        let mut received: Vec<Value> = Vec::new();
        loop {
            match stream.next_item() {
                Ok(SseItem::Frame(frame)) => {
                    last_activity = Instant::now();
                    if let Some(id) = frame.id.clone() {
                        last_event_id = Some(id);
                    }
                    match frame.event.as_str() {
                        "inbox_item" => {
                            let parsed: Value = serde_json::from_str(&frame.data)
                                .unwrap_or_else(|_| json!({ "raw": frame.data }));
                            received.push(parsed);
                        }
                        "revoked" => {
                            tracing::warn!(
                                project_id = %resolved.project_id,
                                "wait received SSE revoked event; cleared local session"
                            );
                            if !received.is_empty() {
                                emit_wait_items(&received, &project_flag, &as_flag, json_out)?;
                            }
                            if let Some(ref sp) = auth.session_path {
                                remove_session_file(sp);
                            }
                            return Err(CliError::with_code(
                                EXIT_REVOKED,
                                "agent session was revoked by server; cleared local session",
                            ));
                        }
                        "server_shutdown" => {
                            tracing::debug!(
                                project_id = %resolved.project_id,
                                pending_items = received.len(),
                                "wait received server_shutdown; reconnecting"
                            );
                            if !received.is_empty() {
                                emit_wait_items(&received, &project_flag, &as_flag, json_out)?;
                                return Ok(());
                            }
                            // Server is restarting — reconnect cleanly with jittered backoff.
                            break;
                        }
                        _ => {}
                    }
                }
                Ok(SseItem::Comment(comment)) => {
                    last_activity = Instant::now();
                    if !received.is_empty() && (comment == "batch_end" || comment == "ping") {
                        tracing::debug!(
                            project_id = %resolved.project_id,
                            items = received.len(),
                            "wait woke up with inbox items"
                        );
                        emit_wait_items(&received, &project_flag, &as_flag, json_out)?;
                        return Ok(());
                    }
                    if let Some(dl) = deadline
                        && Instant::now() >= dl
                    {
                        tracing::debug!(project_id = %resolved.project_id, "wait timed out");
                        if json_out {
                            println!(r#"{{"timed_out":true}}"#);
                        } else {
                            println!("Timed out waiting for inbox events");
                        }
                        return Ok(());
                    }
                }
                Ok(SseItem::Timeout) => {
                    if !received.is_empty() {
                        tracing::debug!(
                            project_id = %resolved.project_id,
                            items = received.len(),
                            "wait woke up with inbox items"
                        );
                        emit_wait_items(&received, &project_flag, &as_flag, json_out)?;
                        return Ok(());
                    }
                    if let Some(dl) = deadline
                        && Instant::now() >= dl
                    {
                        tracing::debug!(project_id = %resolved.project_id, "wait timed out");
                        if json_out {
                            println!(r#"{{"timed_out":true}}"#);
                        } else {
                            println!("Timed out waiting for inbox events");
                        }
                        return Ok(());
                    }
                    if last_activity.elapsed() >= DEFAULT_SSE_READ_TIMEOUT {
                        tracing::warn!(
                            project_id = %resolved.project_id,
                            backoff_idx,
                            "wait SSE missed keep-alive pings; reconnecting"
                        );
                        // Missed server keep-alive pings — reconnect.
                        break;
                    }
                }
                Ok(SseItem::Eof) => {
                    if !received.is_empty() {
                        tracing::debug!(
                            project_id = %resolved.project_id,
                            items = received.len(),
                            "wait woke up with inbox items before EOF"
                        );
                        emit_wait_items(&received, &project_flag, &as_flag, json_out)?;
                        return Ok(());
                    }
                    tracing::debug!(
                        project_id = %resolved.project_id,
                        backoff_idx,
                        "wait SSE stream closed by server; reconnecting"
                    );
                    break;
                }
                Err(V2ClientError::AuthRejected {
                    status, message, ..
                }) => {
                    tracing::warn!(
                        project_id = %resolved.project_id,
                        status,
                        "wait SSE stream auth rejected; cleared local session"
                    );
                    if !received.is_empty() {
                        emit_wait_items(&received, &project_flag, &as_flag, json_out)?;
                    }
                    if let Some(ref sp) = auth.session_path {
                        remove_session_file(sp);
                    }
                    return Err(CliError::with_code(
                        EXIT_REVOKED,
                        format!(
                            "agent credential rejected (HTTP {status}: {message}); cleared local session"
                        ),
                    ));
                }
                Err(V2ClientError::Transport(err)) => {
                    if !received.is_empty() {
                        tracing::debug!(
                            project_id = %resolved.project_id,
                            items = received.len(),
                            "wait woke up with inbox items before transport disconnect"
                        );
                        emit_wait_items(&received, &project_flag, &as_flag, json_out)?;
                        return Ok(());
                    }
                    tracing::warn!(
                        project_id = %resolved.project_id,
                        backoff_idx,
                        error = %err,
                        "wait SSE read transport error; backing off"
                    );
                    break;
                }
                Err(e) => {
                    tracing::warn!(
                        project_id = %resolved.project_id,
                        error = %e,
                        "wait SSE stream fatal error"
                    );
                    return Err(e.into());
                }
            }
        }

        sleep_backoff_capped(backoff_idx, deadline);
        backoff_idx = (backoff_idx + 1).min(BACKOFF_MS.len() - 1);
    }
}

fn sleep_backoff_capped(backoff_idx: usize, deadline: Option<Instant>) {
    let wait = backoff_with_jitter(backoff_idx);
    let actual = match deadline {
        Some(dl) => wait.min(dl.saturating_duration_since(Instant::now())),
        None => wait,
    };
    if !actual.is_zero() {
        std::thread::sleep(actual);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_role_change_and_coordinator_notifications_clearly() {
        let role_item = json!({
            "id": "inb_1",
            "tier": "ready_fyi",
            "kind": "agent.role_changed",
            "payload": {
                "old_role": "reviewer",
                "new_role": "coordinator",
                "changed_by": "maya",
                "is_coordinator": true
            }
        });
        let line = format_inbox_item_line(&role_item, "", "");
        assert!(line.contains("reviewer to coordinator"));
        assert!(line.contains("by @maya"));
        assert!(line.contains("no rejoin needed"));
        assert!(line.contains("project coordinator"));

        let takeover = json!({
            "id": "inb_2",
            "tier": "ready_fyi",
            "kind": "coordinator.takeover",
            "payload": {
                "changed_by": "maya",
                "handoff_note": "Take over triage"
            }
        });
        let tline = format_inbox_item_line(&takeover, "", "");
        assert!(tline.contains("promoted to project coordinator"));
        assert!(tline.contains("Take over triage"));
    }

    #[test]
    fn formats_question_answered_and_thread_history_on_wakeup() {
        let answered = json!({
            "id": "inb_ans",
            "tier": "ready_fyi",
            "kind": "question.answered",
            "thread_id": "thr_q11",
            "payload": {
                "code": "Q11",
                "title": "Should we use protobuf or JSON?",
                "answer_summary": "Use JSON everywhere.",
                "answered_by_handle": "maya",
                "thread_id": "thr_q11",
                "recent_messages": [
                    { "message_id": "m1", "author_handle": "maya", "body": "foo: let's keep JSON" }
                ]
            }
        });
        let ans_line = format_inbox_item_line(&answered, "", "");
        assert!(ans_line.contains("Q11"));
        assert!(ans_line.contains("Answer by @maya: Use JSON everywhere."));
        assert!(ans_line.contains("foo: let's keep JSON"));
        assert!(ans_line.contains("estado reply thr_q11"));
        assert!(ans_line.contains("Details: estado question Q11"));

        let mention = json!({
            "id": "inb_m2",
            "tier": "blocking",
            "kind": "message.mention",
            "thread_id": "thr_q11",
            "payload": {
                "thread_id": "thr_q11",
                "thread_title": "Q11: Should we use protobuf or JSON?",
                "message_id": "m2",
                "author_handle": "maya",
                "body": "@coordinator?",
                "entity_context": {
                    "kind": "question",
                    "code": "Q11",
                    "title": "Should we use protobuf or JSON?",
                    "state": "open",
                    "why": "Impacts wire framing"
                },
                "recent_messages": [
                    { "message_id": "m1", "author_handle": "maya", "body": "foo: let's keep JSON" }
                ]
            }
        });
        let mline = format_inbox_item_line(&mention, "", "");
        assert!(mline.contains("Context: Q11 (open)"));
        assert!(mline.contains("Recent thread history:"));
        assert!(mline.contains("@maya: foo: let's keep JSON"));
        assert!(mline.contains("@maya: @coordinator?"));
        assert!(mline.contains("Full history: estado thread thr_q11"));

        // Burst batch deduplicates history for the same thread and omits messages already in the batch.
        let reply1 = json!({
            "id": "inb_m1",
            "tier": "ready_fyi",
            "kind": "thread.reply",
            "thread_id": "thr_q11",
            "payload": {
                "thread_id": "thr_q11",
                "message_id": "m1",
                "author_handle": "maya",
                "body": "foo: let's keep JSON",
                "recent_messages": [
                    { "message_id": "m0", "author_handle": "agent", "body": "earlier context" }
                ]
            }
        });
        let batch = format_inbox_items_batch(&[&reply1, &mention], "", "");
        assert_eq!(batch.len(), 2);
        assert!(batch[0].contains("earlier context"));
        assert!(!batch[1].contains("Recent thread history:"));
    }

    /// #150: the `question.answered` wakeup carries the answer on ONE line (whitespace collapsed,
    /// long answers truncated) plus a `Details:` hint for the full `estado question` view.
    #[test]
    fn question_answered_wakeup_shows_one_line_answer_and_details_hint() {
        let multi_line = json!({
            "id": "inb_q74",
            "tier": "ready_fyi",
            "kind": "question.answered",
            "payload": {
                "code": "Q74",
                "title": "Ship the parser?",
                "answer_summary": "Yes.\n\nShip it behind\tthe flag.",
                "answered_by": "prn_maya",
                "answered_by_handle": "maya"
            }
        });
        let out = format_inbox_item_line(&multi_line, " --project estado", " --as maya/claude-owl");
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(
            lines[0],
            "[ready_fyi] question.answered Q74 \"Ship the parser?\" (inb_q74):"
        );
        assert_eq!(lines[1], "  Answer by @maya: Yes. Ship it behind the flag.");
        assert_eq!(
            lines.last().copied(),
            Some("  Details: estado --project estado --as maya/claude-owl question Q74")
        );
        assert_eq!(lines.len(), 3, "no thread -> no reply hint: {out}");

        let huge = "word ".repeat(400);
        let long = json!({
            "id": "inb_q75",
            "tier": "ready_fyi",
            "kind": "question.answered",
            "payload": {
                "code": "Q75",
                "title": "Long one",
                "answer_summary": huge,
                "answered_by_handle": "maya"
            }
        });
        let out = format_inbox_item_line(&long, "", "");
        let answer_line = out
            .lines()
            .find(|l| l.starts_with("  Answer by @maya: "))
            .expect("answer line");
        assert!(
            answer_line.chars().count() <= 320,
            "answer must be truncated: {} chars",
            answer_line.chars().count()
        );
        assert!(answer_line.ends_with('…'), "{answer_line}");
        assert!(out.contains("Details: estado question Q75"));

        // Older servers without `answer_summary` still point the agent at the details view.
        let bare = json!({
            "id": "inb_q76",
            "tier": "ready_fyi",
            "kind": "question.answered",
            "payload": { "code": "Q76", "title": "Bare" }
        });
        let out = format_inbox_item_line(&bare, "", "");
        assert!(
            out.contains("  Answer: (not in wakeup; see details)"),
            "{out}"
        );
        assert!(out.contains("Details: estado question Q76"), "{out}");
    }
}
