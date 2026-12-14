//! Remote server sync for the TUI: `/v1/projects` discovery, incremental `/v1/projects/{id}/log`
//! replay, POST replies/messages, and background SSE notifications.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use estado_client::Client;
use estado_client::servers::{SavedServer, load_servers, prepend_server_addr};
use serde_json::Value;

use crate::cli::RecallHow;
use crate::format::parse_all;
use crate::ids::{EntityId, QId};
use crate::presence::Presence;
use crate::replay::{Board, replay};
use crate::summary::ProjectSummary;

const LOG_PAGE: usize = 5000;

/// Events pushed by background SSE watcher threads for remote servers.
#[derive(Clone, Debug)]
pub enum RemoteEvent {
    /// A remote project's log or presence changed.
    ProjectChanged {
        server: String,
        project_id: String,
        presence: Option<Presence>,
    },
    /// A remote server's project list changed (added/removed).
    ProjectsListChanged { server: String },
}

/// Handle to background SSE watchers; dropping stops all threads.
pub struct RemoteWatchers {
    stops: Vec<Arc<AtomicBool>>,
    rx: Receiver<RemoteEvent>,
}

impl RemoteWatchers {
    pub fn spawn(clients: &HashMap<String, Client>) -> Self {
        let (tx, rx) = mpsc::channel();
        let mut stops = Vec::with_capacity(clients.len());
        for (name, client) in clients {
            let stop = Arc::new(AtomicBool::new(false));
            stops.push(Arc::clone(&stop));
            let tx = tx.clone();
            let name = name.clone();
            let client = client.clone();
            std::thread::spawn(move || {
                let mut backoff = Duration::from_secs(1);
                while !stop.load(Ordering::Relaxed) {
                    match client.events() {
                        Ok(stream) => {
                            backoff = Duration::from_secs(1);
                            for (ev, data) in stream {
                                if stop.load(Ordering::Relaxed) {
                                    return;
                                }
                                if ev == "changed"
                                    && let Some(pid) =
                                        data["id"].as_str().or_else(|| data["project"].as_str())
                                {
                                    let presence =
                                        data["presence"].as_str().map(parse_presence_word);
                                    if tx
                                        .send(RemoteEvent::ProjectChanged {
                                            server: name.clone(),
                                            project_id: pid.to_string(),
                                            presence,
                                        })
                                        .is_err()
                                    {
                                        return;
                                    }
                                } else if ev == "projects"
                                    && tx
                                        .send(RemoteEvent::ProjectsListChanged {
                                            server: name.clone(),
                                        })
                                        .is_err()
                                {
                                    return;
                                }
                            }
                        }
                        Err(_) => {
                            sleep_interruptible(&stop, backoff);
                            backoff = (backoff * 2).min(Duration::from_secs(5));
                        }
                    }
                }
            });
        }
        Self { stops, rx }
    }

    pub fn drain(&self) -> Vec<RemoteEvent> {
        let mut out = Vec::new();
        while let Ok(ev) = self.rx.try_recv() {
            out.push(ev);
        }
        out
    }
}

impl Drop for RemoteWatchers {
    fn drop(&mut self) {
        for s in &self.stops {
            s.store(true, Ordering::Relaxed);
        }
    }
}

fn sleep_interruptible(stop: &AtomicBool, dur: Duration) {
    let step = Duration::from_millis(200);
    let mut elapsed = Duration::ZERO;
    while elapsed < dur && !stop.load(Ordering::Relaxed) {
        std::thread::sleep(step.min(dur - elapsed));
        elapsed += step;
    }
}

/// An open remote project backed by incremental `/v1/projects/{id}/log` pulls.
pub struct RemoteProject {
    pub server: String,
    pub client: Client,
    pub project_id: String,
    pub name: String,
    pub log_lines: usize,
    pub log_id: String,
    pub log_text: String,
    pub presence: Presence,
}

impl RemoteProject {
    pub fn open(
        server: String,
        client: Client,
        project_id: String,
        name: String,
        presence: Presence,
    ) -> Result<Self, String> {
        let mut rp = Self {
            server,
            client,
            project_id,
            name,
            log_lines: 0,
            log_id: String::new(),
            log_text: String::new(),
            presence,
        };
        rp.sync()?;
        Ok(rp)
    }

    /// Pull any new log lines from the server. Resets cleanly if `log_id` changed.
    /// Returns `Ok(true)` if new lines were appended or the log was replaced.
    pub fn sync(&mut self) -> Result<bool, String> {
        let mut changed = false;
        let mut reset_tried = false;
        loop {
            let v = self
                .client
                .project_log(&self.project_id, self.log_lines, LOG_PAGE)?;
            let incoming_id = v["log_id"].as_str().unwrap_or("").to_string();
            if !self.log_id.is_empty() && incoming_id != self.log_id && !reset_tried {
                self.log_lines = 0;
                self.log_id.clear();
                self.log_text.clear();
                reset_tried = true;
                changed = true;
                continue;
            }
            if !incoming_id.is_empty() {
                self.log_id = incoming_id;
            }
            if let Some(lines) = v["lines"].as_array() {
                for l in lines {
                    if let Some(s) = l.as_str() {
                        self.log_text.push_str(s);
                        self.log_text.push('\n');
                        changed = true;
                    }
                }
            }
            if let Some(next) = v["next"].as_u64() {
                self.log_lines = next as usize;
            }
            if !v["more"].as_bool().unwrap_or(false) {
                break;
            }
        }
        Ok(changed)
    }

    pub fn board(&self) -> Board {
        replay(&parse_all(&self.log_text))
    }

    pub fn display_name(&self) -> String {
        format!("{}/{}", self.server, self.name)
    }

    pub fn display_name_for(&self, board: &Board) -> String {
        format!(
            "{}/{}",
            self.server,
            board.name.as_deref().unwrap_or(&self.name)
        )
    }

    pub fn reply(&self, q: QId, how: Option<RecallHow>, n: Option<u8>) -> Result<(), String> {
        let how_str = match how {
            None => "ask",
            Some(RecallHow::Accept) => "accept",
            Some(RecallHow::Reject) => "reject",
            Some(RecallHow::Option) => "option",
        };
        let key = idempotency_key("reply");
        self.client
            .reply_question(&self.project_id, &q.to_string(), how_str, n, Some(&key))
            .map(|_| ())
    }

    pub fn send_message(&self, text: &str) -> Result<String, String> {
        self.send_message_on(text, None)
    }

    pub fn send_message_on(
        &self,
        text: &str,
        target: Option<EntityId>,
    ) -> Result<String, String> {
        let key = idempotency_key("msg");
        let target_str = target.map(|t| t.to_string());
        let v = self.client.send_message_on(
            &self.project_id,
            text,
            target_str.as_deref(),
            Some(&key),
        )?;
        Ok(v["m"].as_str().unwrap_or("M?").to_string())
    }

    pub fn rename_project(&self, name: &str) -> Result<(), String> {
        let key = idempotency_key("name");
        self.client
            .rename_project(&self.project_id, name, Some(&key))
            .map(|_| ())
    }
}

fn idempotency_key(tag: &str) -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    format!("tui-{tag}-{}-{nanos}", std::process::id())
}

pub fn parse_presence_word(w: &str) -> Presence {
    match w {
        "listening" => Presence::Listening,
        "active" => Presence::Active,
        _ => Presence::Absent,
    }
}

/// One row on the multi-server All-Projects screen.
#[derive(Clone, Debug)]
pub struct RemoteProjectRef {
    pub server: String,
    pub project_id: String,
    pub name: String,
}

/// Fetch a saved server's projects and convert them into `ProjectSummary` rows.
pub fn connect_server(home: &Path, name: &str) -> Result<(Client, Value), String> {
    if name == "local" {
        let client = Client::local(home)?;
        let v = client.projects()?;
        return Ok((client, v));
    }
    let saved = load_servers(home)
        .into_iter()
        .find(|s| s.name == name)
        .ok_or_else(|| {
            format!("no saved server named {name:?} (connect one with `estado connect <PAIR_URL>`)")
        })?;
    let (client, v, discovered) =
        Client::connect_or_discover(&saved.addrs, &saved.fingerprint, &saved.token)?;
    if let Some(new_addr) = discovered {
        let _ = prepend_server_addr(home, &saved.name, &new_addr);
    }
    Ok((client, v))
}

/// Result of probing all saved remote servers for the All-Projects screen.
pub struct RemoteFetch {
    pub clients: HashMap<String, Client>,
    pub items: Vec<(ProjectSummary, RemoteProjectRef)>,
    pub offline: Vec<String>,
}

/// Connect to every saved server in `~/.estado/servers`, returning connected clients,
/// project rows + remote refs, and offline server notices.
pub fn fetch_all_remote(home: &Path, only_server: Option<&str>) -> RemoteFetch {
    let mut clients = HashMap::new();
    let mut items = Vec::new();
    let mut offline = Vec::new();

    let targets: Vec<(String, Option<SavedServer>)> = match only_server {
        Some("local") => vec![("local".to_string(), None)],
        Some(name) => load_servers(home)
            .into_iter()
            .filter(|s| s.name == name)
            .map(|s| (s.name.clone(), Some(s)))
            .collect(),
        None => load_servers(home)
            .into_iter()
            .map(|s| (s.name.clone(), Some(s)))
            .collect(),
    };

    for (name, saved) in targets {
        let res = match saved {
            Some(s) => Client::connect_or_discover(&s.addrs, &s.fingerprint, &s.token).map(
                |(c, v, discovered)| {
                    if let Some(new_addr) = discovered {
                        let _ = prepend_server_addr(home, &s.name, &new_addr);
                    }
                    (c, v)
                },
            ),
            None => Client::local(home).and_then(|c| c.projects().map(|v| (c, v))),
        };
        match res {
            Ok((client, v)) => {
                clients.insert(name.clone(), client);
                items.extend(summaries_from_json(&name, &v));
            }
            Err(_) => {
                offline.push(name);
            }
        }
    }
    RemoteFetch {
        clients,
        items,
        offline,
    }
}

pub fn summaries_from_json(server: &str, v: &Value) -> Vec<(ProjectSummary, RemoteProjectRef)> {
    let Some(arr) = v["projects"].as_array() else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|p| {
            let id = p["id"].as_str()?.to_string();
            let raw_name = p["name"].as_str().unwrap_or(&id).to_string();
            let path = p["path"].as_str().unwrap_or("").to_string();
            let last = p["last"].as_str().and_then(|s| s.parse().ok());
            let presence = p["presence"].as_str().map(parse_presence_word);
            let summary = ProjectSummary {
                root: PathBuf::from(format!("remote://{server}/{id}")),
                name: format!("{server}/{raw_name}"),
                about: p["about"].as_str().map(String::from),
                done: p["done"].as_u64().unwrap_or(0) as usize,
                total: p["total"].as_u64().unwrap_or(0) as usize,
                active: p["active"].as_u64().unwrap_or(0) as usize,
                stalled: p["stalled"].as_u64().unwrap_or(0) as usize,
                open_q: p["open_questions"].as_u64().unwrap_or(0) as usize,
                last,
                missing: p["missing"].as_bool().unwrap_or(false) || path.is_empty(),
                presence,
            };
            let rref = RemoteProjectRef {
                server: server.to_string(),
                project_id: id,
                name: raw_name,
            };
            Some((summary, rref))
        })
        .collect()
}

/// Plain-text summary for non-terminal `estado --server NAME` output.
pub fn render_server_status(server: &str, v: &Value) -> String {
    let items = summaries_from_json(server, v);
    if items.is_empty() {
        return format!("{server}: no projects registered\n");
    }
    let mut out = format!("estado · server {server} · {} projects\n", items.len());
    for (s, r) in items {
        let q = if s.open_q > 0 {
            format!(" · {} open Q", s.open_q)
        } else {
            String::new()
        };
        let pres = s
            .presence
            .map(|p| format!(" · {}", p.label()))
            .unwrap_or_default();
        out.push_str(&format!("  {}  {}/{}{q}{pres}\n", r.name, s.done, s.total));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn summaries_from_json_parses_projects() {
        let v = json!({
            "projects": [{
                "id": "abc123",
                "name": "demo-app",
                "path": "/home/u/demo-app",
                "about": "Demo project",
                "done": 3,
                "total": 5,
                "active": 1,
                "stalled": 0,
                "open_questions": 2,
                "presence": "listening",
                "last": "2026-12-10T15:00:00Z",
                "missing": false
            }]
        });
        let items = summaries_from_json("work", &v);
        assert_eq!(items.len(), 1);
        let (s, r) = &items[0];
        assert_eq!(s.name, "work/demo-app");
        assert_eq!(s.open_q, 2);
        assert_eq!(s.presence, Some(Presence::Listening));
        assert_eq!(r.server, "work");
        assert_eq!(r.project_id, "abc123");
        assert_eq!(r.name, "demo-app");
    }
}
