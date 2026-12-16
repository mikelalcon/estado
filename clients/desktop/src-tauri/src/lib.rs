use estado_client::v2::{DEFAULT_SSE_READ_TIMEOUT, SseItem, V2Client, V2ClientError};
#[cfg(any(mobile, test))]
use serde::Deserialize;
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Manager, State};
#[cfg(mobile)]
use tauri_plugin_barcode_scanner as _;

/// Poll interval used on SSE sockets so `v2_unsubscribe_sse` stops background threads promptly.
const SSE_POLL_TIMEOUT: Duration = Duration::from_secs(2);
/// Upper bound on reconnect backoff for dropped SSE streams.
const SSE_MAX_BACKOFF: Duration = Duration::from_secs(10);
/// Default mDNS LAN discovery timeout.
const DEFAULT_DISCOVER_TIMEOUT_MS: u64 = 2_500;
/// Bounds for mDNS LAN discovery timeout.
const MIN_DISCOVER_TIMEOUT_MS: u64 = 200;
const MAX_DISCOVER_TIMEOUT_MS: u64 = 15_000;

/// Tauri event name emitted for incoming v2 SSE frames.
const V2_SSE_EVENT: &str = "estado:v2_sse";

#[cfg(not(mobile))]
const TRAY_ID: &str = "estado-tray";

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct V2SsePayload {
    stream_id: String,
    event: String,
    data: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct VoiceCapabilities {
    pub android_recognizer: bool,
    pub macos_dictation: bool,
}

#[cfg(mobile)]
struct BarcodeScannerHandle(tauri::plugin::PluginHandle<tauri::Wry>);

#[cfg(mobile)]
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct QrScanRequest {
    windowed: bool,
    formats: Vec<&'static str>,
    camera_direction: &'static str,
}

#[cfg(any(mobile, test))]
#[derive(Debug, Deserialize)]
struct CameraPermissionResponse {
    #[serde(default)]
    camera: Option<String>,
}

#[cfg(any(mobile, test))]
#[derive(Debug, Deserialize)]
struct QrScanResponse {
    #[serde(default)]
    content: Option<String>,
}

#[cfg(any(mobile, test))]
fn is_camera_permission_granted(resp: &CameraPermissionResponse) -> bool {
    resp.camera
        .as_deref()
        .is_some_and(|s| s.trim().eq_ignore_ascii_case("granted"))
}

#[cfg(any(mobile, test))]
fn is_qr_scan_cancelled(msg: &str) -> bool {
    let lower = msg.trim().to_ascii_lowercase();
    lower == "cancelled"
        || lower == "canceled"
        || lower.contains("user cancelled")
        || lower.contains("user canceled")
        || lower.contains("scan cancelled")
        || lower.contains("scan canceled")
}

#[cfg(any(mobile, test))]
fn extract_qr_content(resp: QrScanResponse) -> Option<String> {
    resp.content.filter(|s| !s.trim().is_empty())
}

#[cfg(mobile)]
fn init_barcode_scanner_plugin() -> tauri::plugin::TauriPlugin<tauri::Wry> {
    #[cfg(target_os = "ios")]
    tauri::ios_plugin_binding!(init_plugin_barcode_scanner);

    tauri::plugin::Builder::new("barcode-scanner")
        .setup(|app, api| {
            #[cfg(target_os = "android")]
            let handle =
                api.register_android_plugin("app.tauri.barcodescanner", "BarcodeScannerPlugin")?;
            #[cfg(target_os = "ios")]
            let handle = api.register_ios_plugin(init_plugin_barcode_scanner)?;
            app.manage(BarcodeScannerHandle(handle));
            Ok(())
        })
        .build()
}

struct SseHandle {
    stop: Arc<AtomicBool>,
}

struct AppState {
    sse_streams: Mutex<HashMap<String, SseHandle>>,
}

type SharedState = Arc<AppState>;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl AppState {
    fn new() -> Self {
        Self {
            sse_streams: Mutex::new(HashMap::new()),
        }
    }

    #[cfg(not(mobile))]
    fn stop_all_sse(&self) {
        let handles: Vec<SseHandle> = lock(&self.sse_streams).drain().map(|(_, h)| h).collect();
        for handle in handles {
            handle.stop.store(true, Ordering::Relaxed);
        }
    }
}

fn is_current_stream(state: &SharedState, stream_id: &str, stop: &Arc<AtomicBool>) -> bool {
    if stop.load(Ordering::Relaxed) {
        return false;
    }
    lock(&state.sse_streams)
        .get(stream_id)
        .is_some_and(|h| Arc::ptr_eq(&h.stop, stop))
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

/// True iff `raw_url` uses plaintext `http://` targeting a loopback host
/// (`127.0.0.1`, `localhost`, or `[::1]`).
fn is_loopback_http_url(raw_url: &str) -> bool {
    let trimmed = raw_url.trim();
    let Some(rest) = trimmed.strip_prefix("http://") else {
        return false;
    };
    let authority = rest.split('/').next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') {
        return false;
    }
    let host = if let Some(after_open) = authority.strip_prefix('[') {
        match after_open.split_once(']') {
            Some((ipv6, _)) => ipv6,
            None => return false,
        }
    } else if let Some((h, _)) = authority.rsplit_once(':') {
        if h.contains(':') {
            return false;
        }
        h
    } else {
        authority
    };
    estado_client::v2::is_loopback_host(host)
}

/// Construct a [`V2Client`] honoring loopback plaintext HTTP (`127.0.0.1`/`localhost`/`[::1]`),
/// strict SHA-256 leaf fingerprint pinning when `tls_sha256` is supplied, and WebPKI HTTPS
/// otherwise.
fn build_v2_client(url: &str, tls_sha256: Option<&str>) -> Result<V2Client, String> {
    let fp = tls_sha256.map(str::trim).filter(|s| !s.is_empty());
    let allow_insecure_http = is_loopback_http_url(url);
    V2Client::new(url, fp, allow_insecure_http).map_err(|e| e.to_string())
}

/// Normalize an incoming IPC request body:
/// - `None` or `Some(Value::Null)` -> no body (`None`).
/// - `Some(Value::String(s))` -> empty/whitespace yields `None`; valid JSON text is parsed so
///   callers that pass `JSON.stringify(obj)` are not double-encoded on the wire.
/// - Any other JSON value is forwarded as-is.
fn normalize_request_body(body: Option<Value>) -> Option<Value> {
    match body {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                None
            } else {
                match serde_json::from_str::<Value>(trimmed) {
                    Ok(parsed) => Some(parsed),
                    Err(_) => Some(Value::String(s)),
                }
            }
        }
        Some(other) => Some(other),
    }
}

fn execute_v2_request(
    url: &str,
    tls_sha256: Option<&str>,
    method: &str,
    path: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> Result<Value, String> {
    let client = build_v2_client(url, tls_sha256)?;
    let method_upper = method.trim().to_ascii_uppercase();
    let token_clean = token.map(str::trim).filter(|s| !s.is_empty());
    let normalized_body = normalize_request_body(body);
    match client.request_json(
        &method_upper,
        path,
        token_clean,
        normalized_body.as_ref(),
        None,
    ) {
        Ok((status, val)) => Ok(json!({ "status": status, "body": val, "data": val })),
        Err(V2ClientError::HttpStatus { status, body, .. }) => {
            Ok(json!({ "status": status, "body": body, "data": body }))
        }
        Err(V2ClientError::AuthRejected {
            status,
            code,
            message,
        }) => {
            let err_body = match code {
                Some(c) => json!({ "error": { "code": c, "message": message } }),
                None => json!({ "error": { "message": message } }),
            };
            Ok(json!({ "status": status, "body": err_body, "data": err_body }))
        }
        Err(err) => Err(err.to_string()),
    }
}

fn pct_encode_query(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn build_sse_path(project_id: Option<&str>) -> String {
    match project_id.map(str::trim).filter(|s| !s.is_empty()) {
        Some(pid) => format!("/v1/events/stream?project_id={}", pct_encode_query(pid)),
        None => "/v1/events/stream".to_string(),
    }
}

#[cfg(any(not(mobile), test))]
fn format_tray_badge(count: u32) -> (String, String) {
    if count == 0 {
        (String::new(), "Estado".to_string())
    } else if count == 1 {
        ("1".to_string(), "Estado — 1 item needs you".to_string())
    } else {
        (
            count.to_string(),
            format!("Estado — {count} items need you"),
        )
    }
}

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

    let show = MenuItemBuilder::with_id("show", "Show Estado").build(app)?;
    let quit = MenuItemBuilder::with_id("quit", "Quit Estado").build(app)?;
    let menu = MenuBuilder::new(app)
        .item(&show)
        .separator()
        .item(&quit)
        .build()?;

    let mut builder = TrayIconBuilder::with_id(TRAY_ID)
        .menu(&menu)
        .tooltip("Estado")
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id().as_ref() {
            "show" => show_main_window(app),
            "quit" => {
                if let Some(st) = app.try_state::<SharedState>() {
                    st.stop_all_sse();
                }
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

// ---------------------------------------------------------------------------
// Estado v2 IPC Commands
// ---------------------------------------------------------------------------

#[tauri::command]
async fn v2_request(
    url: String,
    tls_sha256: Option<String>,
    method: String,
    path: String,
    token: Option<String>,
    body: Option<Value>,
) -> Result<Value, String> {
    blocking(move || {
        execute_v2_request(
            &url,
            tls_sha256.as_deref(),
            &method,
            &path,
            token.as_deref(),
            body,
        )
    })
    .await
}

#[tauri::command]
fn v2_subscribe_sse(
    app: AppHandle,
    state: State<'_, SharedState>,
    stream_id: String,
    url: String,
    tls_sha256: Option<String>,
    token: Option<String>,
    project_id: Option<String>,
) -> Result<(), String> {
    let stream_id = stream_id.trim().to_string();
    if stream_id.is_empty() {
        return Err("stream_id must not be empty".into());
    }
    let client = build_v2_client(&url, tls_sha256.as_deref())?;
    let path = build_sse_path(project_id.as_deref());
    let token_clean = token
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from);

    let stop = Arc::new(AtomicBool::new(false));
    {
        let mut streams = lock(&state.sse_streams);
        if let Some(prev) = streams.insert(
            stream_id.clone(),
            SseHandle {
                stop: Arc::clone(&stop),
            },
        ) {
            prev.stop.store(true, Ordering::Relaxed);
        }
    }

    let st = Arc::clone(state.inner());
    std::thread::spawn(move || {
        let mut backoff = Duration::from_secs(1);
        let mut last_event_id: Option<String> = None;

        while is_current_stream(&st, &stream_id, &stop) {
            match client.stream_sse_with_timeout(
                &path,
                token_clean.as_deref(),
                last_event_id.as_deref(),
                SSE_POLL_TIMEOUT,
            ) {
                Ok(mut stream) => {
                    let mut last_activity = Instant::now();
                    let mut auth_fatal: Option<String> = None;
                    backoff = Duration::from_secs(1);

                    if is_current_stream(&st, &stream_id, &stop) {
                        let _ = app.emit(
                            V2_SSE_EVENT,
                            V2SsePayload {
                                stream_id: stream_id.clone(),
                                event: "connected".into(),
                                data: "{}".into(),
                            },
                        );
                    }

                    while is_current_stream(&st, &stream_id, &stop) {
                        match stream.next_item() {
                            Ok(SseItem::Frame(frame)) => {
                                last_activity = Instant::now();
                                backoff = Duration::from_secs(1);
                                if let Some(id) = stream.last_event_id() {
                                    last_event_id = Some(id.to_string());
                                }
                                if !is_current_stream(&st, &stream_id, &stop) {
                                    return;
                                }
                                let _ = app.emit(
                                    V2_SSE_EVENT,
                                    V2SsePayload {
                                        stream_id: stream_id.clone(),
                                        event: frame.event,
                                        data: frame.data,
                                    },
                                );
                            }
                            Ok(SseItem::Comment(_)) => {
                                last_activity = Instant::now();
                            }
                            Ok(SseItem::Timeout) => {
                                if last_activity.elapsed() >= DEFAULT_SSE_READ_TIMEOUT {
                                    break;
                                }
                            }
                            Ok(SseItem::Eof) => {
                                break;
                            }
                            Err(V2ClientError::AuthRejected {
                                status,
                                code,
                                message,
                            }) => {
                                auth_fatal = Some(
                                    json!({
                                        "status": status,
                                        "code": code,
                                        "message": message,
                                    })
                                    .to_string(),
                                );
                                break;
                            }
                            Err(_) => {
                                break;
                            }
                        }
                    }

                    if let Some(err_data) = auth_fatal {
                        if is_current_stream(&st, &stream_id, &stop) {
                            let _ = app.emit(
                                V2_SSE_EVENT,
                                V2SsePayload {
                                    stream_id: stream_id.clone(),
                                    event: "revoked".into(),
                                    data: err_data,
                                },
                            );
                        }
                        break;
                    }
                }
                Err(V2ClientError::AuthRejected {
                    status,
                    code,
                    message,
                }) => {
                    if is_current_stream(&st, &stream_id, &stop) {
                        let _ = app.emit(
                            V2_SSE_EVENT,
                            V2SsePayload {
                                stream_id: stream_id.clone(),
                                event: "revoked".into(),
                                data: json!({
                                    "status": status,
                                    "code": code,
                                    "message": message,
                                })
                                .to_string(),
                            },
                        );
                    }
                    break;
                }
                Err(V2ClientError::Config(message)) => {
                    if is_current_stream(&st, &stream_id, &stop) {
                        let _ = app.emit(
                            V2_SSE_EVENT,
                            V2SsePayload {
                                stream_id: stream_id.clone(),
                                event: "error".into(),
                                data: json!({ "message": message }).to_string(),
                            },
                        );
                    }
                    break;
                }
                Err(_) => {}
            }

            if !is_current_stream(&st, &stream_id, &stop) {
                return;
            }
            let _ = app.emit(
                V2_SSE_EVENT,
                V2SsePayload {
                    stream_id: stream_id.clone(),
                    event: "reconnecting".into(),
                    data: "{}".into(),
                },
            );
            sleep_interruptible(&stop, backoff);
            backoff = (backoff * 2).min(SSE_MAX_BACKOFF);
        }

        let mut streams = lock(&st.sse_streams);
        if streams
            .get(&stream_id)
            .is_some_and(|h| Arc::ptr_eq(&h.stop, &stop))
        {
            streams.remove(&stream_id);
        }
    });

    Ok(())
}

#[tauri::command]
fn v2_unsubscribe_sse(state: State<'_, SharedState>, stream_id: String) -> Result<(), String> {
    if let Some(handle) = lock(&state.sse_streams).remove(stream_id.trim()) {
        handle.stop.store(true, Ordering::Relaxed);
    }
    Ok(())
}

#[tauri::command]
async fn v2_discover_lan(
    fingerprint: String,
    timeout_ms: Option<u64>,
) -> Result<Option<String>, String> {
    blocking(move || {
        let ms = timeout_ms
            .unwrap_or(DEFAULT_DISCOVER_TIMEOUT_MS)
            .clamp(MIN_DISCOVER_TIMEOUT_MS, MAX_DISCOVER_TIMEOUT_MS);
        let addrs = estado_client::discover::discover_by_fingerprint(
            fingerprint.trim(),
            Duration::from_millis(ms),
        );
        Ok(addrs.into_iter().next().map(|addr| format!("https://{addr}")))
    })
    .await
}

#[tauri::command]
fn set_tray_badge(app: AppHandle, count: u32) -> Result<(), String> {
    #[cfg(not(mobile))]
    {
        let (title, tooltip) = format_tray_badge(count);
        if let Some(tray) = app.tray_by_id(TRAY_ID) {
            tray.set_title(Some(title))
                .map_err(|e| format!("failed to update tray title: {e}"))?;
            tray.set_tooltip(Some(tooltip))
                .map_err(|e| format!("failed to update tray tooltip: {e}"))?;
        }
    }
    #[cfg(mobile)]
    {
        let _ = (app, count);
    }
    Ok(())
}

fn ensure_notification_permission(
    check: impl FnOnce() -> Result<tauri_plugin_notification::PermissionState, String>,
    request: impl FnOnce() -> Result<tauri_plugin_notification::PermissionState, String>,
) -> Result<bool, String> {
    use tauri_plugin_notification::PermissionState;

    match check()? {
        PermissionState::Granted => Ok(true),
        PermissionState::Prompt | PermissionState::PromptWithRationale => {
            Ok(request()? == PermissionState::Granted)
        }
        PermissionState::Denied => Ok(false),
    }
}

#[tauri::command]
async fn v2_notify(app: AppHandle, title: String, body: String) -> Result<(), String> {
    blocking(move || {
        use tauri_plugin_notification::NotificationExt;

        let notification = app.notification();
        let granted = ensure_notification_permission(
            || {
                notification
                    .permission_state()
                    .map_err(|e| format!("failed to check notification permission: {e}"))
            },
            || {
                notification
                    .request_permission()
                    .map_err(|e| format!("failed to request notification permission: {e}"))
            },
        )?;

        if !granted {
            return Err(
                "Notification permission denied. Enable notifications for Estado in device settings."
                    .into(),
            );
        }

        notification
            .builder()
            .title(&title)
            .body(&body)
            .show()
            .map_err(|e| format!("failed to send notification: {e}"))
    })
    .await
}

#[tauri::command]
fn v2_can_scan_qr() -> bool {
    cfg!(mobile)
}

#[tauri::command]
async fn v2_scan_qr(app: AppHandle) -> Result<Option<String>, String> {
    #[cfg(mobile)]
    {
        let scanner = app
            .try_state::<BarcodeScannerHandle>()
            .ok_or_else(|| "QR barcode scanner plugin is not initialized".to_string())?
            .0
            .clone();

        let checked: CameraPermissionResponse = scanner
            .run_mobile_plugin_async("checkPermissions", json!({}))
            .await
            .map_err(|e| format!("failed to check camera permission: {e}"))?;

        if !is_camera_permission_granted(&checked) {
            let requested: CameraPermissionResponse = scanner
                .run_mobile_plugin_async("requestPermissions", json!({}))
                .await
                .map_err(|e| format!("failed to request camera permission: {e}"))?;

            if !is_camera_permission_granted(&requested) {
                return Err(
                    "Camera permission denied. Enable camera access for Estado in device settings to scan QR codes."
                        .into(),
                );
            }
        }

        let req = QrScanRequest {
            windowed: false,
            formats: vec!["QR_CODE"],
            camera_direction: "back",
        };

        match scanner
            .run_mobile_plugin_async::<QrScanResponse>("scan", req)
            .await
        {
            Ok(resp) => Ok(extract_qr_content(resp)),
            Err(tauri::plugin::mobile::PluginInvokeError::InvokeRejected(err)) => {
                let detail = err.to_string();
                if err
                    .message
                    .as_deref()
                    .is_some_and(is_qr_scan_cancelled)
                    || is_qr_scan_cancelled(&detail)
                {
                    Ok(None)
                } else if detail.trim().is_empty() {
                    Err("QR scan failed".into())
                } else {
                    Err(format!("QR scan failed: {detail}"))
                }
            }
            Err(err) => {
                let detail = err.to_string();
                if is_qr_scan_cancelled(&detail) {
                    Ok(None)
                } else {
                    Err(format!("QR scan failed: {detail}"))
                }
            }
        }
    }
    #[cfg(not(mobile))]
    {
        let _ = app;
        Err("QR camera scanning is only supported on mobile devices".into())
    }
}

// ---------------------------------------------------------------------------
// Native Platform Helpers
// ---------------------------------------------------------------------------

#[tauri::command]
fn is_mobile() -> bool {
    cfg!(mobile)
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

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let builder = tauri::Builder::default().plugin(tauri_plugin_notification::init());

    #[cfg(mobile)]
    let builder = builder.plugin(init_barcode_scanner_plugin());

    let builder = builder.setup(|app| {
        let app_state: SharedState = Arc::new(AppState::new());
        app.manage(app_state);
        #[cfg(not(mobile))]
        let _ = setup_tray(app);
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
            v2_request,
            v2_subscribe_sse,
            v2_unsubscribe_sse,
            v2_discover_lan,
            set_tray_badge,
            v2_notify,
            v2_can_scan_qr,
            v2_scan_qr,
            is_mobile,
            voice_capabilities,
            start_native_dictation,
        ])
        .run(tauri::generate_context!())
        .expect("error while running Estado");
}

#[cfg(test)]
mod tests {
    use super::*;
    use estado_client::v2::V2Transport;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    #[test]
    fn tray_badge_formatting() {
        assert_eq!(format_tray_badge(0), ("".to_string(), "Estado".to_string()));
        assert_eq!(
            format_tray_badge(1),
            ("1".to_string(), "Estado — 1 item needs you".to_string())
        );
        assert_eq!(
            format_tray_badge(7),
            ("7".to_string(), "Estado — 7 items need you".to_string())
        );
    }

    #[test]
    fn v2_client_builder_selects_expected_transport() {
        let local = build_v2_client("http://127.0.0.1:4123", None).expect("loopback ip");
        assert_eq!(local.transport(), &V2Transport::LoopbackHttp);

        let localhost = build_v2_client("http://localhost:4123", None).expect("localhost");
        assert_eq!(localhost.transport(), &V2Transport::LoopbackHttp);

        let ipv6_local = build_v2_client("http://[::1]:4123", None).expect("ipv6 loopback");
        assert_eq!(ipv6_local.transport(), &V2Transport::LoopbackHttp);

        // Plaintext HTTP to non-loopback LAN/remote hosts must be refused.
        let err = build_v2_client("http://192.168.1.42:4123", None)
            .expect_err("non-loopback http should fail");
        assert!(err.contains("refusing plaintext http://"));

        // Pinned TLS requires a valid 64-char hex SHA-256 fingerprint.
        let fp = "a".repeat(64);
        let pinned = build_v2_client("https://192.168.1.42:4123", Some(&fp)).expect("pinned tls");
        assert_eq!(
            pinned.transport(),
            &V2Transport::PinnedTls {
                fingerprint: fp.clone()
            }
        );

        let bad_fp = build_v2_client("https://192.168.1.42:4123", Some("not-a-sha256"))
            .expect_err("short fingerprint should fail");
        assert!(bad_fp.contains("64-char SHA-256"));

        // Empty/whitespace fingerprint falls back to WebPKI HTTPS.
        let webpki =
            build_v2_client("https://estado.example.com", Some("   ")).expect("webpki https");
        assert_eq!(webpki.transport(), &V2Transport::WebPkiHttps);
    }

    #[test]
    fn sse_path_encodes_optional_project_id() {
        assert_eq!(build_sse_path(None), "/v1/events/stream");
        assert_eq!(build_sse_path(Some("   ")), "/v1/events/stream");
        assert_eq!(
            build_sse_path(Some("proj_abc-123")),
            "/v1/events/stream?project_id=proj_abc-123"
        );
        assert_eq!(
            build_sse_path(Some("a/b c&d")),
            "/v1/events/stream?project_id=a%2Fb%20c%26d"
        );
    }

    #[test]
    fn execute_v2_request_returns_structured_status_and_body() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let addr = listener.local_addr().expect("local addr");

        let server = std::thread::spawn(move || {
            for (status_line, resp_body) in [
                ("200 OK", r#"{"ok":true,"items":[1,2]}"#),
                (
                    "401 Unauthorized",
                    r#"{"error":{"code":"unauthorized","message":"token expired"}}"#,
                ),
                (
                    "404 Not Found",
                    r#"{"error":{"code":"not_found","message":"missing project"}}"#,
                ),
            ] {
                let (mut sock, _) = listener.accept().expect("accept");
                let mut buf = [0u8; 2048];
                let _ = sock.read(&mut buf);
                let resp = format!(
                    "HTTP/1.1 {status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp_body}",
                    resp_body.len()
                );
                sock.write_all(resp.as_bytes()).expect("write response");
            }
        });

        let base_url = format!("http://{addr}");

        let ok = execute_v2_request(
            &base_url,
            None,
            "post",
            "/v1/health",
            None,
            Some(Value::String(r#"{"code":"123456"}"#.to_string())),
        )
        .expect("200 should return Ok");
        assert_eq!(ok["status"], 200);
        assert_eq!(ok["body"]["ok"], true);
        assert_eq!(ok["data"]["ok"], true);
        assert_eq!(ok["body"]["items"], json!([1, 2]));

        let unauth =
            execute_v2_request(&base_url, None, "GET", "/v1/me", Some("bad_tok"), None)
                .expect("401 should return structured status/body");
        assert_eq!(unauth["status"], 401);
        assert_eq!(unauth["body"]["error"]["code"], "unauthorized");
        assert_eq!(unauth["data"]["error"]["code"], "unauthorized");
        assert_eq!(unauth["body"]["error"]["message"], "token expired");

        let missing = execute_v2_request(&base_url, None, "GET", "/v1/projects/nope", None, None)
            .expect("404 should return structured status/body");
        assert_eq!(missing["status"], 404);
        assert_eq!(missing["body"]["error"]["code"], "not_found");
        assert_eq!(missing["data"]["error"]["code"], "not_found");

        server.join().expect("server thread");
    }

    #[test]
    fn normalize_request_body_unwraps_json_string_without_double_encoding() {
        assert_eq!(normalize_request_body(None), None);
        assert_eq!(normalize_request_body(Some(Value::Null)), None);
        assert_eq!(
            normalize_request_body(Some(Value::String("   ".into()))),
            None
        );
        assert_eq!(
            normalize_request_body(Some(Value::String(r#"{"a":1,"b":"hi"}"#.into()))),
            Some(json!({ "a": 1, "b": "hi" }))
        );
        assert_eq!(
            normalize_request_body(Some(json!({ "direct": true }))),
            Some(json!({ "direct": true }))
        );
    }

    #[test]
    fn qr_scanner_helpers_handle_permissions_payloads_and_cancellation() {
        assert_eq!(v2_can_scan_qr(), cfg!(mobile));

        assert!(is_camera_permission_granted(&CameraPermissionResponse {
            camera: Some("granted".into()),
        }));
        assert!(is_camera_permission_granted(&CameraPermissionResponse {
            camera: Some("GRANTED".into()),
        }));
        assert!(!is_camera_permission_granted(&CameraPermissionResponse {
            camera: Some("denied".into()),
        }));
        assert!(!is_camera_permission_granted(&CameraPermissionResponse {
            camera: Some("prompt".into()),
        }));
        assert!(!is_camera_permission_granted(&CameraPermissionResponse {
            camera: None,
        }));

        assert!(is_qr_scan_cancelled("cancelled"));
        assert!(is_qr_scan_cancelled("Cancelled"));
        assert!(is_qr_scan_cancelled("canceled"));
        assert!(is_qr_scan_cancelled("User cancelled scan"));
        assert!(!is_qr_scan_cancelled("No camera available"));
        assert!(!is_qr_scan_cancelled("Camera permission denied"));

        assert_eq!(
            extract_qr_content(QrScanResponse {
                content: Some("estado://pair?u=https://10.0.0.1:4123".into()),
            }),
            Some("estado://pair?u=https://10.0.0.1:4123".into())
        );
        assert_eq!(
            extract_qr_content(QrScanResponse {
                content: Some("   ".into()),
            }),
            None
        );
        assert_eq!(extract_qr_content(QrScanResponse { content: None }), None);
    }

    #[test]
    fn notification_permission_requests_only_when_promptable() {
        use std::cell::Cell;
        use tauri_plugin_notification::PermissionState;

        // Already granted: should succeed without prompting.
        let requested = Cell::new(false);
        assert_eq!(
            ensure_notification_permission(
                || Ok(PermissionState::Granted),
                || {
                    requested.set(true);
                    Ok(PermissionState::Granted)
                }
            ),
            Ok(true)
        );
        assert!(!requested.get());

        // Prompt -> user allows.
        let requested = Cell::new(false);
        assert_eq!(
            ensure_notification_permission(
                || Ok(PermissionState::Prompt),
                || {
                    requested.set(true);
                    Ok(PermissionState::Granted)
                }
            ),
            Ok(true)
        );
        assert!(requested.get());

        // PromptWithRationale -> user denies.
        let requested = Cell::new(false);
        assert_eq!(
            ensure_notification_permission(
                || Ok(PermissionState::PromptWithRationale),
                || {
                    requested.set(true);
                    Ok(PermissionState::Denied)
                }
            ),
            Ok(false)
        );
        assert!(requested.get());

        // Already denied: should not re-prompt.
        let requested = Cell::new(false);
        assert_eq!(
            ensure_notification_permission(
                || Ok(PermissionState::Denied),
                || {
                    requested.set(true);
                    Ok(PermissionState::Granted)
                }
            ),
            Ok(false)
        );
        assert!(!requested.get());

        // Check error propagates without requesting.
        let requested = Cell::new(false);
        assert_eq!(
            ensure_notification_permission(
                || Err("check boom".into()),
                || {
                    requested.set(true);
                    Ok(PermissionState::Granted)
                }
            ),
            Err("check boom".into())
        );
        assert!(!requested.get());
    }
}
