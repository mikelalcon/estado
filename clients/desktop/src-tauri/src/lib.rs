use estado_client::servers::{
    SavedServer, check_server_name, load_servers, parse_pair_url, prepend_server_addr,
    remove_server, save_server,
};
use estado_client::{Client, EventsCancel};
use serde::Serialize;
use serde_json::Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Manager, State};

/// Backoff used by background watchers when a server rejects credentials (HTTP 401/403).
const AUTH_BACKOFF: Duration = Duration::from_secs(60);
/// Coalesce back-to-back `changed` SSE events so bursts don't hammer `/v1/projects`.
const PROJECTS_COALESCE: Duration = Duration::from_millis(250);

#[cfg(not(mobile))]
const TRAY_ID: &str = "estado-tray";

#[derive(Clone, Debug, Serialize)]
pub struct ServerSnapshot {
    pub name: String,
    pub is_local: bool,
    pub online: bool,
    pub addr: Option<String>,
    pub error: Option<String>,
    pub projects: Vec<Value>,
}

#[derive(Clone, Debug, Serialize)]
struct ProjectChangedEvent {
    server: String,
    project_id: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct PairDeviceResponse {
    pub name: String,
    pub is_new: bool,
    pub url: String,
    pub addrs: Vec<String>,
    pub qr_svg: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct PairedClientInfo {
    pub name: String,
    pub created: String,
}

struct WatcherHandle {
    stop: Arc<AtomicBool>,
    cancel: Arc<Mutex<Option<EventsCancel>>>,
}

impl WatcherHandle {
    fn stop_and_cancel(&self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(c) = lock(&self.cancel).take() {
            c.cancel();
        }
    }
}

fn is_current_watcher(state: &SharedState, name: &str, stop: &Arc<AtomicBool>) -> bool {
    if stop.load(Ordering::Relaxed) {
        return false;
    }
    lock(&state.watchers)
        .get(name)
        .is_some_and(|w| Arc::ptr_eq(&w.stop, stop))
}

struct AppState {
    home: PathBuf,
    /// Active clients by server name ("local" or saved remote server name).
    clients: Mutex<HashMap<String, Client>>,
    /// Latest server snapshots by name.
    snapshots: Mutex<HashMap<String, ServerSnapshot>>,
    /// Background SSE watcher cancellation flags by server name.
    watchers: Mutex<HashMap<String, WatcherHandle>>,
}

type SharedState = Arc<AppState>;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl AppState {
    fn new(home: PathBuf) -> Self {
        Self {
            home,
            clients: Mutex::new(HashMap::new()),
            snapshots: Mutex::new(HashMap::new()),
            watchers: Mutex::new(HashMap::new()),
        }
    }

    fn client_for(&self, server: &str) -> Result<Client, String> {
        if let Some(c) = lock(&self.clients).get(server).cloned() {
            return Ok(c);
        }
        if server == "local" {
            let c = Client::local(&self.home)?;
            lock(&self.clients).insert("local".to_string(), c.clone());
            return Ok(c);
        }
        let saved = load_servers(&self.home)
            .into_iter()
            .find(|s| s.name == server)
            .ok_or_else(|| format!("unknown server: {server}"))?;
        let (c, _, discovered) =
            Client::connect_or_discover(&saved.addrs, &saved.fingerprint, &saved.token)?;
        if let Some(new_addr) = discovered {
            let _ = prepend_server_addr(&self.home, &saved.name, &new_addr);
        }
        lock(&self.clients).insert(server.to_string(), c.clone());
        Ok(c)
    }

    fn evict_client(&self, server: &str, stale: &Client) {
        let mut clients = lock(&self.clients);
        if clients.get(server).is_some_and(|c| c.addr == stale.addr) {
            clients.remove(server);
        }
    }

    /// Run an RPC with the cached `Client` for `server`. On a transport or auth failure,
    /// evicts the stale cached client so subsequent calls reconnect cleanly; when
    /// `retry_once` is true (idempotent operations) and the client came from cache,
    /// transparently reconnects and retries once.
    fn with_client<T>(
        &self,
        server: &str,
        retry_once: bool,
        f: impl Fn(&Client) -> Result<T, String>,
    ) -> Result<T, String> {
        let cached = lock(&self.clients).get(server).cloned();
        let (client, was_cached) = match cached {
            Some(c) => (c, true),
            None => (self.client_for(server)?, false),
        };
        let is_stale = |c: &Client, err: &str| {
            err.starts_with(&format!("{}: ", c.addr)) || estado_client::is_auth_error(err)
        };
        match f(&client) {
            Ok(v) => Ok(v),
            Err(e) => {
                if is_stale(&client, &e) {
                    self.evict_client(server, &client);
                    if retry_once
                        && was_cached
                        && !estado_client::is_auth_error(&e)
                        && let Ok(fresh) = self.client_for(server)
                    {
                        return f(&fresh).inspect_err(|e2| {
                            if is_stale(&fresh, e2) {
                                self.evict_client(server, &fresh);
                            }
                        });
                    }
                }
                Err(e)
            }
        }
    }

    fn ordered_snapshots(&self) -> Vec<ServerSnapshot> {
        let saved = load_servers(&self.home);
        let map = lock(&self.snapshots);
        let mut out = Vec::new();
        #[cfg(not(mobile))]
        if let Some(local) = map.get("local") {
            out.push(local.clone());
        } else {
            out.push(ServerSnapshot {
                name: "local".into(),
                is_local: true,
                online: false,
                addr: None,
                error: Some("connecting to local estado serve...".into()),
                projects: Vec::new(),
            });
        }
        for s in saved {
            if let Some(snap) = map.get(&s.name) {
                out.push(snap.clone());
            } else {
                out.push(ServerSnapshot {
                    name: s.name,
                    is_local: false,
                    online: false,
                    addr: s.addrs.first().cloned(),
                    error: Some("connecting...".into()),
                    projects: Vec::new(),
                });
            }
        }
        out
    }

    #[cfg(not(mobile))]
    fn total_open_questions(&self) -> u64 {
        lock(&self.snapshots)
            .values()
            .filter(|s| s.online)
            .flat_map(|s| s.projects.iter())
            .map(|p| p["open_questions"].as_u64().unwrap_or(0))
            .sum()
    }
}

#[cfg(not(mobile))]
fn update_tray_badge(app: &AppHandle, state: &AppState) {
    let total = state.total_open_questions();
    if let Some(tray) = app.tray_by_id(TRAY_ID) {
        let title = if total > 0 {
            format!("{total}Q")
        } else {
            String::new()
        };
        let tooltip = if total > 0 {
            format!("estado · {total} open question(s)")
        } else {
            "estado · all caught up".to_string()
        };
        let _ = tray.set_title(Some(title));
        let _ = tray.set_tooltip(Some(tooltip));
    }
}

#[cfg(mobile)]
fn update_tray_badge(_app: &AppHandle, _state: &AppState) {}

#[cfg(not(mobile))]
fn show_main_window(app: &AppHandle) {
    if let Some(win) = app.get_webview_window("main") {
        let _ = win.unminimize();
        let _ = win.show();
        let _ = win.set_focus();
    }
}

#[cfg(not(mobile))]
fn setup_tray(app: &tauri::App) -> tauri::Result<()> {
    use tauri::menu::{MenuBuilder, MenuItemBuilder};
    use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};

    let show = MenuItemBuilder::with_id("show", "Show estado").build(app)?;
    let refresh = MenuItemBuilder::with_id("refresh", "Refresh all servers").build(app)?;
    let quit = MenuItemBuilder::with_id("quit", "Quit estado").build(app)?;
    let menu = MenuBuilder::new(app)
        .items(&[&show, &refresh])
        .separator()
        .item(&quit)
        .build()?;

    let mut builder = TrayIconBuilder::with_id(TRAY_ID)
        .menu(&menu)
        .tooltip("estado")
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id().as_ref() {
            "show" => show_main_window(app),
            "refresh" => {
                let _ = app.emit("estado://tray-refresh", ());
            }
            "quit" => {
                app.exit(0);
            }
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                show_main_window(tray.app_handle());
            }
        });

    if let Some(icon) = app.default_window_icon().cloned() {
        builder = builder.icon(icon);
    }

    let _ = builder.build(app)?;
    Ok(())
}

fn extract_projects(v: &Value) -> Vec<Value> {
    v["projects"].as_array().cloned().unwrap_or_default()
}

fn fetch_snapshot(
    home: &Path,
    name: &str,
    saved: Option<&SavedServer>,
) -> (Option<Client>, ServerSnapshot) {
    if name == "local" {
        match Client::local(home) {
            Ok(client) => match client.projects() {
                Ok(v) => {
                    let addr = Some(client.addr.clone());
                    let snap = ServerSnapshot {
                        name: "local".into(),
                        is_local: true,
                        online: true,
                        addr,
                        error: None,
                        projects: extract_projects(&v),
                    };
                    (Some(client), snap)
                }
                Err(e) => (
                    None,
                    ServerSnapshot {
                        name: "local".into(),
                        is_local: true,
                        online: false,
                        addr: Some(client.addr),
                        error: Some(e),
                        projects: Vec::new(),
                    },
                ),
            },
            Err(e) => (
                None,
                ServerSnapshot {
                    name: "local".into(),
                    is_local: true,
                    online: false,
                    addr: None,
                    error: Some(e),
                    projects: Vec::new(),
                },
            ),
        }
    } else if let Some(s) = saved {
        match Client::connect_or_discover(&s.addrs, &s.fingerprint, &s.token) {
            Ok((client, v, discovered)) => {
                if let Some(new_addr) = discovered {
                    let _ = prepend_server_addr(home, &s.name, &new_addr);
                }
                let addr = Some(client.addr.clone());
                let snap = ServerSnapshot {
                    name: s.name.clone(),
                    is_local: false,
                    online: true,
                    addr,
                    error: None,
                    projects: extract_projects(&v),
                };
                (Some(client), snap)
            }
            Err(e) => (
                None,
                ServerSnapshot {
                    name: s.name.clone(),
                    is_local: false,
                    online: false,
                    addr: s.addrs.first().cloned(),
                    error: Some(e),
                    projects: Vec::new(),
                },
            ),
        }
    } else {
        (
            None,
            ServerSnapshot {
                name: name.to_string(),
                is_local: false,
                online: false,
                addr: None,
                error: Some("server not found".into()),
                projects: Vec::new(),
            },
        )
    }
}

fn spawn_watcher(app: AppHandle, state: SharedState, name: String, saved: Option<SavedServer>) {
    let stop = Arc::new(AtomicBool::new(false));
    let cancel_slot: Arc<Mutex<Option<EventsCancel>>> = Arc::new(Mutex::new(None));
    {
        let mut watchers = lock(&state.watchers);
        if let Some(prev) = watchers.insert(
            name.clone(),
            WatcherHandle {
                stop: Arc::clone(&stop),
                cancel: Arc::clone(&cancel_slot),
            },
        ) {
            prev.stop_and_cancel();
        }
    }
    std::thread::spawn(move || {
        let mut backoff = Duration::from_secs(1);
        let mut saved = saved;
        let mut had_stream_before = false;
        while is_current_watcher(&state, &name, &stop) {
            let (client_opt, snap) = fetch_snapshot(&state.home, &name, saved.as_ref());
            if !is_current_watcher(&state, &name, &stop) {
                return;
            }
            // Keep the watcher's in-memory address list up to date if mDNS discovered a new IP.
            if let (Some(s), Some(active_addr)) = (saved.as_mut(), snap.addr.as_ref())
                && snap.online
                && s.addrs.first() != Some(active_addr)
            {
                s.addrs.retain(|a| a != active_addr);
                s.addrs.insert(0, active_addr.clone());
                s.addrs.truncate(8);
            }
            {
                let mut clients = lock(&state.clients);
                if !is_current_watcher(&state, &name, &stop) {
                    return;
                }
                match &client_opt {
                    Some(c) => {
                        clients.insert(name.clone(), c.clone());
                    }
                    None => {
                        clients.remove(&name);
                    }
                }
            }
            {
                let mut snapshots = lock(&state.snapshots);
                if !is_current_watcher(&state, &name, &stop) {
                    return;
                }
                snapshots.insert(name.clone(), snap.clone());
            }
            update_tray_badge(&app, &state);
            let _ = app.emit("estado://server-update", &snap);

            let Some(client) = client_opt else {
                if snap
                    .error
                    .as_deref()
                    .is_some_and(estado_client::is_auth_error)
                {
                    sleep_interruptible(&stop, AUTH_BACKOFF);
                } else {
                    sleep_interruptible(&stop, backoff);
                    backoff = (backoff * 2).min(Duration::from_secs(10));
                }
                continue;
            };

            let mut received_hello = false;
            let mut auth_failed: Option<String> = None;
            let mut last_projects_fetch: Option<Instant> = None;
            match client.events() {
                Ok(mut stream) => {
                    *lock(&cancel_slot) = Some(stream.cancel_handle());
                    if !is_current_watcher(&state, &name, &stop) {
                        if let Some(c) = lock(&cancel_slot).take() {
                            c.cancel();
                        }
                        return;
                    }
                    while let Some((ev_name, data)) = stream.next_until(&stop) {
                        if !is_current_watcher(&state, &name, &stop) {
                            break;
                        }
                        if ev_name == "hello" {
                            received_hello = true;
                            backoff = Duration::from_secs(1);
                            if had_stream_before {
                                let _ = app.emit(
                                    "estado://project-changed",
                                    ProjectChangedEvent {
                                        server: name.clone(),
                                        project_id: "*".to_string(),
                                    },
                                );
                            }
                            had_stream_before = true;
                            continue;
                        }
                        let should_fetch_projects = match ev_name.as_str() {
                            "projects" => true,
                            "changed" => {
                                last_projects_fetch.is_none_or(|t| t.elapsed() >= PROJECTS_COALESCE)
                            }
                            _ => false,
                        };
                        if should_fetch_projects {
                            match client.projects() {
                                Ok(v) => {
                                    last_projects_fetch = Some(Instant::now());
                                    if !is_current_watcher(&state, &name, &stop) {
                                        break;
                                    }
                                    let updated = ServerSnapshot {
                                        name: name.clone(),
                                        is_local: name == "local",
                                        online: true,
                                        addr: Some(client.addr.clone()),
                                        error: None,
                                        projects: extract_projects(&v),
                                    };
                                    lock(&state.snapshots).insert(name.clone(), updated.clone());
                                    update_tray_badge(&app, &state);
                                    let _ = app.emit("estado://server-update", &updated);
                                }
                                Err(e) if estado_client::is_auth_error(&e) => {
                                    auth_failed = Some(e);
                                    break;
                                }
                                Err(_) => {}
                            }
                        }
                        if ev_name == "changed"
                            && let Some(pid) =
                                data["id"].as_str().or_else(|| data["project"].as_str())
                        {
                            if !is_current_watcher(&state, &name, &stop) {
                                break;
                            }
                            let _ = app.emit(
                                "estado://project-changed",
                                ProjectChangedEvent {
                                    server: name.clone(),
                                    project_id: pid.to_string(),
                                },
                            );
                        }
                    }
                    *lock(&cancel_slot) = None;
                }
                Err(e) if estado_client::is_auth_error(&e) => {
                    auth_failed = Some(e);
                }
                Err(_) => {}
            }
            if !is_current_watcher(&state, &name, &stop) {
                return;
            }
            if let Some(err) = auth_failed {
                lock(&state.clients).remove(&name);
                let failed_snap = ServerSnapshot {
                    name: name.clone(),
                    is_local: name == "local",
                    online: false,
                    addr: Some(client.addr.clone()),
                    error: Some(err),
                    projects: Vec::new(),
                };
                lock(&state.snapshots).insert(name.clone(), failed_snap.clone());
                update_tray_badge(&app, &state);
                let _ = app.emit("estado://server-update", &failed_snap);
                sleep_interruptible(&stop, AUTH_BACKOFF);
            } else if received_hello {
                sleep_interruptible(&stop, Duration::from_secs(1));
            } else {
                sleep_interruptible(&stop, backoff);
                backoff = (backoff * 2).min(Duration::from_secs(10));
            }
        }
    });
}

fn sleep_interruptible(stop: &AtomicBool, dur: Duration) {
    let step = Duration::from_millis(200);
    let mut elapsed = Duration::ZERO;
    while elapsed < dur && !stop.load(Ordering::Relaxed) {
        std::thread::sleep(step.min(dur - elapsed));
        elapsed += step;
    }
}

async fn blocking<T, F>(f: F) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, String> + Send + 'static,
{
    tauri::async_runtime::spawn_blocking(f)
        .await
        .map_err(|e| format!("background task failed: {e}"))?
}

#[tauri::command]
fn is_mobile() -> bool {
    cfg!(mobile)
}

#[derive(Clone, Debug, Serialize)]
pub struct VoiceCapabilities {
    pub android_recognizer: bool,
    pub macos_dictation: bool,
}

#[tauri::command]
fn voice_capabilities() -> VoiceCapabilities {
    VoiceCapabilities {
        android_recognizer: cfg!(target_os = "android"),
        macos_dictation: cfg!(target_os = "macos"),
    }
}

#[tauri::command]
fn start_native_dictation(app: AppHandle) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        app.run_on_main_thread(|| {
            use objc2::sel;
            use objc2_app_kit::NSApplication;
            // SAFETY: run_on_main_thread guarantees we are on the macOS main thread.
            let mtm = unsafe { objc2::MainThreadMarker::new_unchecked() };
            let ns_app = NSApplication::sharedApplication(mtm);
            unsafe {
                ns_app.sendAction_to_from(sel!(startDictation:), None, None);
            }
        })
        .map_err(|e| format!("failed to trigger macOS dictation: {e}"))
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = app;
        Err("native desktop dictation is only available on macOS".into())
    }
}

#[tauri::command]
fn list_servers(state: State<'_, SharedState>) -> Vec<ServerSnapshot> {
    state.ordered_snapshots()
}

#[tauri::command]
async fn refresh_all(
    app: AppHandle,
    state: State<'_, SharedState>,
) -> Result<Vec<ServerSnapshot>, String> {
    let st = Arc::clone(state.inner());
    blocking(move || {
        let saved_servers = load_servers(&st.home);
        std::thread::scope(|scope| {
            #[cfg(not(mobile))]
            {
                let st_local = &st;
                let app_local = &app;
                scope.spawn(move || {
                    let (local_client, local_snap) = fetch_snapshot(&st_local.home, "local", None);
                    {
                        let mut clients = lock(&st_local.clients);
                        if let Some(c) = local_client {
                            clients.insert("local".into(), c);
                        } else {
                            clients.remove("local");
                        }
                    }
                    lock(&st_local.snapshots).insert("local".into(), local_snap.clone());
                    let _ = app_local.emit("estado://server-update", &local_snap);
                });
            }

            for saved in &saved_servers {
                let st_ref = &st;
                let app_ref = &app;
                scope.spawn(move || {
                    let (c_opt, snap) = fetch_snapshot(&st_ref.home, &saved.name, Some(saved));
                    {
                        let mut clients = lock(&st_ref.clients);
                        if let Some(c) = c_opt {
                            clients.insert(saved.name.clone(), c);
                        } else {
                            clients.remove(&saved.name);
                        }
                    }
                    lock(&st_ref.snapshots).insert(saved.name.clone(), snap.clone());
                    let _ = app_ref.emit("estado://server-update", &snap);
                });
            }
        });
        update_tray_badge(&app, &st);
        Ok(st.ordered_snapshots())
    })
    .await
}

#[tauri::command]
async fn get_project_view(
    state: State<'_, SharedState>,
    server: String,
    project_id: String,
) -> Result<Value, String> {
    let st = Arc::clone(state.inner());
    blocking(move || st.with_client(&server, true, |c| c.project_view(&project_id))).await
}

#[tauri::command]
async fn reply_question(
    state: State<'_, SharedState>,
    server: String,
    project_id: String,
    q: String,
    how: String,
    n: Option<u8>,
    idempotency_key: Option<String>,
) -> Result<Value, String> {
    let st = Arc::clone(state.inner());
    blocking(move || {
        st.with_client(&server, idempotency_key.is_some(), |c| {
            c.reply_question(&project_id, &q, &how, n, idempotency_key.as_deref())
        })
    })
    .await
}

#[tauri::command]
async fn reply_question_text(
    state: State<'_, SharedState>,
    server: String,
    project_id: String,
    q: String,
    text: String,
    idempotency_key: Option<String>,
) -> Result<Value, String> {
    let st = Arc::clone(state.inner());
    blocking(move || {
        st.with_client(&server, idempotency_key.is_some(), |c| {
            c.reply_question_text(&project_id, &q, &text, idempotency_key.as_deref())
        })
    })
    .await
}

#[tauri::command]
async fn send_message(
    state: State<'_, SharedState>,
    server: String,
    project_id: String,
    text: String,
    target: Option<String>,
    to: Option<String>,
    idempotency_key: Option<String>,
) -> Result<Value, String> {
    let st = Arc::clone(state.inner());
    blocking(move || {
        st.with_client(&server, idempotency_key.is_some(), |c| {
            c.send_message_to(
                &project_id,
                &text,
                target.as_deref(),
                to.as_deref(),
                idempotency_key.as_deref(),
            )
        })
    })
    .await
}

#[tauri::command]
async fn set_master(
    state: State<'_, SharedState>,
    server: String,
    project_id: String,
    handle: String,
    note: Option<String>,
    idempotency_key: Option<String>,
) -> Result<Value, String> {
    let st = Arc::clone(state.inner());
    blocking(move || {
        st.with_client(&server, idempotency_key.is_some(), |c| {
            c.set_master(
                &project_id,
                &handle,
                note.as_deref(),
                idempotency_key.as_deref(),
            )
        })
    })
    .await
}

#[tauri::command]
async fn set_task_priority(
    state: State<'_, SharedState>,
    server: String,
    project_id: String,
    task_id: String,
    priority: u8,
    idempotency_key: Option<String>,
) -> Result<Value, String> {
    let st = Arc::clone(state.inner());
    blocking(move || {
        st.with_client(&server, idempotency_key.is_some(), |c| {
            c.set_task_priority(&project_id, &task_id, priority, idempotency_key.as_deref())
        })
    })
    .await
}

#[tauri::command]
async fn rename_project(
    app: AppHandle,
    state: State<'_, SharedState>,
    server: String,
    project_id: String,
    name: String,
    idempotency_key: Option<String>,
) -> Result<Vec<ServerSnapshot>, String> {
    let st = Arc::clone(state.inner());
    blocking(move || {
        st.with_client(&server, idempotency_key.is_some(), |c| {
            c.rename_project(&project_id, &name, idempotency_key.as_deref())
        })?;
        let saved = if server == "local" {
            None
        } else {
            load_servers(&st.home)
                .into_iter()
                .find(|s| s.name == server)
        };
        let (client_opt, snap) = fetch_snapshot(&st.home, &server, saved.as_ref());
        if let Some(c) = client_opt {
            lock(&st.clients).insert(server.clone(), c);
        }
        lock(&st.snapshots).insert(server.clone(), snap.clone());
        let _ = app.emit("estado://server-update", &snap);
        let _ = app.emit(
            "estado://project-changed",
            ProjectChangedEvent { server, project_id },
        );
        update_tray_badge(&app, &st);
        Ok(st.ordered_snapshots())
    })
    .await
}

#[tauri::command]
async fn forget_project(
    app: AppHandle,
    state: State<'_, SharedState>,
    server: String,
    project_id: String,
) -> Result<Vec<ServerSnapshot>, String> {
    let st = Arc::clone(state.inner());
    blocking(move || {
        st.with_client(&server, true, |c| c.forget_project(&project_id))?;
        let saved = if server == "local" {
            None
        } else {
            load_servers(&st.home)
                .into_iter()
                .find(|s| s.name == server)
        };
        let (client_opt, snap) = fetch_snapshot(&st.home, &server, saved.as_ref());
        if let Some(c) = client_opt {
            lock(&st.clients).insert(server.clone(), c);
        }
        lock(&st.snapshots).insert(server, snap.clone());
        let _ = app.emit("estado://server-update", &snap);
        update_tray_badge(&app, &st);
        Ok(st.ordered_snapshots())
    })
    .await
}

#[tauri::command]
async fn add_server(
    app: AppHandle,
    state: State<'_, SharedState>,
    pair_url: String,
    custom_name: Option<String>,
) -> Result<ServerSnapshot, String> {
    let st = Arc::clone(state.inner());
    blocking(move || {
        let parsed = parse_pair_url(&pair_url)?;
        let raw_name = custom_name
            .filter(|s| !s.trim().is_empty())
            .or(parsed.name)
            .unwrap_or_else(|| "remote".to_string());
        let name = check_server_name(&raw_name)?;
        let (client, v, discovered) =
            Client::connect_or_discover(&parsed.addrs, &parsed.fingerprint, &parsed.token)?;
        let (lan, other) = estado_client::partition_lan_first(&parsed.addrs);
        let mut ordered_addrs = Vec::new();
        if let Some(new_addr) = discovered {
            ordered_addrs.push(new_addr);
        }
        if !ordered_addrs.contains(&client.addr) {
            ordered_addrs.insert(0, client.addr.clone());
        }
        for a in lan.into_iter().chain(other) {
            if !ordered_addrs.contains(&a) {
                ordered_addrs.push(a);
            }
        }
        ordered_addrs.truncate(8);
        let saved = SavedServer {
            name: name.clone(),
            addrs: ordered_addrs,
            fingerprint: parsed.fingerprint,
            token: parsed.token,
        };
        save_server(&st.home, saved.clone())?;
        let snap = ServerSnapshot {
            name: name.clone(),
            is_local: false,
            online: true,
            addr: Some(client.addr.clone()),
            error: None,
            projects: extract_projects(&v),
        };
        lock(&st.clients).insert(name.clone(), client);
        lock(&st.snapshots).insert(name.clone(), snap.clone());
        update_tray_badge(&app, &st);
        let _ = app.emit("estado://server-update", &snap);
        spawn_watcher(app, Arc::clone(&st), name, Some(saved));
        Ok(snap)
    })
    .await
}

#[tauri::command]
async fn remove_remote_server(
    app: AppHandle,
    state: State<'_, SharedState>,
    name: String,
) -> Result<Vec<ServerSnapshot>, String> {
    let st = Arc::clone(state.inner());
    blocking(move || {
        if name == "local" {
            return Err("cannot remove the local server".into());
        }
        remove_server(&st.home, &name)?;
        if let Some(w) = lock(&st.watchers).remove(&name) {
            w.stop_and_cancel();
        }
        lock(&st.clients).remove(&name);
        lock(&st.snapshots).remove(&name);
        update_tray_badge(&app, &st);
        Ok(st.ordered_snapshots())
    })
    .await
}

#[tauri::command]
async fn pair_local_device(
    state: State<'_, SharedState>,
    device_name: String,
    custom_addr: Option<String>,
) -> Result<PairDeviceResponse, String> {
    #[cfg(mobile)]
    {
        let _ = (state, device_name, custom_addr);
        Err("pairing local server is only available on desktop".into())
    }
    #[cfg(not(mobile))]
    {
        let st = Arc::clone(state.inner());
        blocking(move || {
            let addrs: Vec<String> = custom_addr
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .into_iter()
                .collect();
            let now = estado_core::clock::stamp(&estado_core::clock::now());
            let payload = estado_server::pair_device(&st.home, device_name.trim(), &addrs, &now)
                .map_err(|e| e.to_string())?;
            Ok(PairDeviceResponse {
                name: payload.name,
                is_new: payload.is_new,
                url: payload.url,
                addrs: payload.addrs,
                qr_svg: payload.qr_svg,
            })
        })
        .await
    }
}

#[tauri::command]
async fn list_local_paired_clients(
    state: State<'_, SharedState>,
) -> Result<Vec<PairedClientInfo>, String> {
    #[cfg(mobile)]
    {
        let _ = state;
        Ok(Vec::new())
    }
    #[cfg(not(mobile))]
    {
        let st = Arc::clone(state.inner());
        blocking(move || {
            Ok(estado_server::creds::clients(&st.home)
                .into_iter()
                .map(|c| PairedClientInfo {
                    name: c.name,
                    created: c.created,
                })
                .collect())
        })
        .await
    }
}

#[tauri::command]
async fn revoke_local_client(
    state: State<'_, SharedState>,
    device_name: String,
) -> Result<Vec<PairedClientInfo>, String> {
    #[cfg(mobile)]
    {
        let _ = (state, device_name);
        Err("revoking local devices is only available on desktop".into())
    }
    #[cfg(not(mobile))]
    {
        let st = Arc::clone(state.inner());
        blocking(move || {
            estado_server::creds::revoke(&st.home, device_name.trim())
                .map_err(|e| e.to_string())?;
            Ok(estado_server::creds::clients(&st.home)
                .into_iter()
                .map(|c| PairedClientInfo {
                    name: c.name,
                    created: c.created,
                })
                .collect())
        })
        .await
    }
}

fn resolve_home(app: &AppHandle) -> PathBuf {
    #[cfg(mobile)]
    if let Ok(dir) = app.path().app_data_dir() {
        return dir;
    }
    let _ = app;
    std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let builder = tauri::Builder::default().plugin(tauri_plugin_notification::init());

    #[cfg(mobile)]
    let builder = builder.plugin(tauri_plugin_barcode_scanner::init());

    let builder = builder.setup(|app| {
        let handle = app.handle().clone();
        let home = resolve_home(&handle);
        let app_state: SharedState = Arc::new(AppState::new(home.clone()));
        app.manage(Arc::clone(&app_state));
        #[cfg(not(mobile))]
        let _ = setup_tray(app);
        #[cfg(not(mobile))]
        spawn_watcher(handle.clone(), Arc::clone(&app_state), "local".into(), None);
        for saved in load_servers(&home) {
            spawn_watcher(
                handle.clone(),
                Arc::clone(&app_state),
                saved.name.clone(),
                Some(saved),
            );
        }
        Ok(())
    });

    #[cfg(not(mobile))]
    let builder = builder.on_window_event(|window, event| {
        if let tauri::WindowEvent::CloseRequested { api, .. } = event {
            api.prevent_close();
            let _ = window.hide();
        }
    });

    builder
        .invoke_handler(tauri::generate_handler![
            is_mobile,
            voice_capabilities,
            start_native_dictation,
            list_servers,
            refresh_all,
            get_project_view,
            reply_question,
            reply_question_text,
            send_message,
            set_master,
            set_task_priority,
            rename_project,
            forget_project,
            add_server,
            remove_remote_server,
            pair_local_device,
            list_local_paired_clients,
            revoke_local_client,
        ])
        .run(tauri::generate_context!())
        .expect("error while running estado desktop");
}
