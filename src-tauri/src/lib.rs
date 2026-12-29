// Gitterdone desktop shell — Tauri port of the former Electron main process.
//
// It opens one window onto the live web app (https://app.gitterdone.org), shows
// a branded splash until the app paints, runs an always-on-top Focus pill, keeps
// the window warm on macOS, and self-updates from GitHub Releases. The web app
// talks to it through the window.gd* bridge defined in scripts/*-bridge.js
// (injected as Tauri initialization scripts — the contextBridge replacement).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use tauri::{
    AppHandle, Emitter, Manager, PhysicalPosition, PhysicalSize, Url,
    WebviewUrl, WebviewWindow, WebviewWindowBuilder, WindowEvent,
};
use tauri_plugin_global_shortcut::{GlobalShortcutExt, Shortcut, ShortcutState};
use tauri_plugin_opener::OpenerExt;
use tauri_plugin_updater::UpdaterExt;

#[cfg(target_os = "macos")]
use tauri::{RunEvent, TitleBarStyle};

mod badge;
#[cfg(target_os = "macos")]
mod notify;
#[cfg(target_os = "macos")]
mod passkeys;
#[cfg(target_os = "macos")]
mod push;
mod pending_update;
mod security;
use pending_update::PendingUpdate;

// The pill's resting footprint and how far it slides during the show/hide tween.
const PILL_W: f64 = 400.0;
const PILL_H: f64 = 56.0;
const PILL_SLIDE: f64 = 18.0;
const MIN_SPLASH_MS: u64 = 2000;
/// The Focus pill's own global shortcut; a quick-task shortcut may not take it.
const PILL_SHORTCUT: &str = "CommandOrControl+Shift+F";

/// The live web app. The optional override must still pass the packaged origin
/// allowlist; it cannot grant native access to another deployment.
fn app_url() -> String {
    std::env::var("GITTERDONE_URL").unwrap_or_else(|_| "https://app.gitterdone.org".to_string())
}

/// Shared mutable shell state (the Tauri equivalent of the Electron main's
/// module-level `let` variables).
struct AppState {
    /// User-tuned pill appear/dismiss timing: (duration ms, easing "out" | "io").
    pill_anim: Mutex<(f64, String)>,
    /// An advertised update, downloaded/installed only when the user clicks.
    pending_update: PendingUpdate<tauri_plugin_updater::Update>,
    /// True once a real quit is underway, so keep-warm doesn't swallow the close.
    quitting: AtomicBool,
    /// True once the splash has been dismissed (CAS-guarded; happens exactly once).
    splash_removed: AtomicBool,
    /// When the splash became visible — used to enforce the MIN_SPLASH_MS floor.
    splash_shown_at: Mutex<Instant>,
    /// True once the main web app has finished a page load at least once.
    main_loaded: AtomicBool,
    /// Heartbeat for the sleep/wake detector.
    last_tick: Mutex<Instant>,
    /// The OS-wide "Create task" shortcuts now registered, one per slot the person can fill.
    quick_shortcuts: Mutex<[Option<Shortcut>; security::QUICK_TASK_SLOTS]>,
    /// Number of the latest quick-task request; an older request that loses the race is dropped.
    quick_seq: std::sync::atomic::AtomicU64,
}

impl AppState {
    fn new() -> Self {
        Self {
            pill_anim: Mutex::new((200.0, "out".to_string())),
            pending_update: PendingUpdate::new(),
            quitting: AtomicBool::new(false),
            splash_removed: AtomicBool::new(false),
            splash_shown_at: Mutex::new(Instant::now()),
            main_loaded: AtomicBool::new(false),
            last_tick: Mutex::new(Instant::now()),
            quick_shortcuts: Mutex::new(Default::default()),
            quick_seq: std::sync::atomic::AtomicU64::new(0),
        }
    }
}

// ---- Easing (matches the Electron pill's expo curves) ------------------------
fn expo_out(t: f64) -> f64 {
    if t >= 1.0 {
        1.0
    } else {
        1.0 - 2f64.powf(-10.0 * t)
    }
}
fn expo_in_out(t: f64) -> f64 {
    if t <= 0.0 {
        0.0
    } else if t >= 1.0 {
        1.0
    } else if t < 0.5 {
        2f64.powf(20.0 * t - 10.0) / 2.0
    } else {
        (2.0 - 2f64.powf(-20.0 * t + 10.0)) / 2.0
    }
}

/// Primary monitor geometry in logical pixels: (width, height, origin_x, origin_y).
fn primary_logical(app: &AppHandle) -> (f64, f64, f64, f64) {
    if let Ok(Some(m)) = app.primary_monitor() {
        let s = m.scale_factor();
        let sz = m.size();
        let pos = m.position();
        (
            sz.width as f64 / s,
            sz.height as f64 / s,
            pos.x as f64 / s,
            pos.y as f64 / s,
        )
    } else {
        (1440.0, 900.0, 0.0, 0.0)
    }
}

/// Reload the live URL — recovers from any blank/broken state so the user never
/// has to reload or restart by hand.
fn reload_main(app: &AppHandle) {
    if let Some(m) = app.get_webview_window("main") {
        if let Ok(u) = security::trusted_app_url(&app_url()) {
            let _ = m.navigate(u);
        }
    }
}

/// Forward a diagnostic line to stdout and append it to gd-session.log, so the
/// session/login lifecycle is capturable without a terminal.
fn log_line(app: &AppHandle, msg: &str) {
    let msg = security::bounded_log_message(msg);
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let line = format!("{ts} {msg}");
    println!("{line}");
    if let Ok(dir) = app.path().app_data_dir() {
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("gd-session.log");
        if std::fs::metadata(&path).is_ok_and(|meta| meta.len() >= 8 * 1024 * 1024) {
            return;
        }
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
        {
            use std::io::Write;
            let _ = writeln!(f, "{line}");
        }
    }
}

// ---- Splash ------------------------------------------------------------------
/// Dismiss the splash and reveal the main window — exactly once.
fn finish_splash(app: &AppHandle) {
    let state = app.state::<AppState>();
    if state.splash_removed.swap(true, Ordering::SeqCst) {
        return;
    }
    if let Some(s) = app.get_webview_window("splash") {
        let _ = s.close();
    }
    if let Some(m) = app.get_webview_window("main") {
        let _ = m.show();
        let _ = m.set_focus();
    }
}

/// The app reported it painted a real screen. Drop the splash — but never before
/// the MIN_SPLASH_MS floor, so it always reads as intentional.
fn request_finish_splash(app: &AppHandle) {
    let state = app.state::<AppState>();
    if state.splash_removed.load(Ordering::SeqCst) {
        return;
    }
    let elapsed = state.splash_shown_at.lock().unwrap().elapsed().as_millis() as u64;
    let wait = MIN_SPLASH_MS.saturating_sub(elapsed);
    let app = app.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(wait));
        finish_splash(&app);
    });
}

// ---- Focus pill --------------------------------------------------------------
/// Slide the pill up (show) or down (hide), using the user-tuned duration/easing.
/// NOTE: Tauri has no cross-platform window-opacity, so this is slide-only — the
/// Electron version also cross-faded. See MIGRATION.md.
fn animate_pill(app: &AppHandle, dir_in: bool) {
    let (ms, ease) = {
        let state = app.state::<AppState>();
        let g = state.pill_anim.lock().unwrap();
        (g.0, g.1.clone())
    };
    let pill = match app.get_webview_window("pill") {
        Some(p) => p,
        None => return,
    };
    let scale = pill.scale_factor().unwrap_or(1.0);
    let slide = PILL_SLIDE * scale;
    let dur = ms.clamp(50.0, 2000.0);
    let rest = match pill.outer_position() {
        Ok(p) => p,
        Err(_) => return,
    };
    let rest_x = rest.x;
    let rest_y = rest.y as f64;

    if dir_in {
        let _ = pill.set_position(PhysicalPosition::new(rest_x, (rest_y + slide) as i32));
        let _ = pill.show();
    }

    let app = app.clone();
    std::thread::spawn(move || {
        let t0 = Instant::now();
        loop {
            let p = (t0.elapsed().as_millis() as f64 / dur).min(1.0);
            let e = if ease == "io" { expo_in_out(p) } else { expo_out(p) };
            let pill = match app.get_webview_window("pill") {
                Some(x) => x,
                None => return,
            };
            let y = if dir_in {
                rest_y + slide * (1.0 - e)
            } else {
                rest_y + slide * e
            };
            let _ = pill.set_position(PhysicalPosition::new(rest_x, y as i32));
            if p >= 1.0 {
                if !dir_in {
                    let _ = pill.hide();
                    let _ = pill.set_position(PhysicalPosition::new(rest_x, rest_y as i32));
                }
                return;
            }
            std::thread::sleep(Duration::from_millis(16));
        }
    });
}

/// Build the pill window (hidden). If `show_after`, slide it in once its page has
/// had a moment to lay out.
fn create_pill(app: &AppHandle, show_after: bool) {
    let (w, h, x, y) = primary_logical(app);
    let px = x + (w - PILL_W) / 2.0;
    let py = y + h - PILL_H - 24.0;
    let pill_url: Url = match security::trusted_app_url(&app_url()).and_then(|url| {
        url.join("pill").map_err(|_| "Invalid pill URL")
    }) {
        Ok(u) => u,
        Err(_) => return,
    };
    let script = include_str!("../scripts/pill-bridge.js");
    let nav_app = app.clone();
    let popup_app = app.clone();
    let built = WebviewWindowBuilder::new(app, "pill", WebviewUrl::External(pill_url))
        .initialization_script(script)
        .on_navigation(move |url| navigation(&nav_app, url))
        .on_new_window(move |url, _| {
            open_external(&popup_app, &url);
            tauri::webview::NewWindowResponse::Deny
        })
        .inner_size(PILL_W, PILL_H)
        .position(px, py)
        .resizable(false)
        .minimizable(false)
        .maximizable(false)
        .decorations(false)
        .transparent(true)
        .shadow(false)
        .always_on_top(true)
        .visible_on_all_workspaces(true)
        .skip_taskbar(true)
        .focused(false)
        .visible(false)
        .build();
    if built.is_ok() && show_after {
        let app = app.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(400));
            animate_pill(&app, true);
        });
    }
}

/// Bring the pill up (creating it on first use).
fn show_pill(app: &AppHandle) {
    match app.get_webview_window("pill") {
        Some(p) => {
            if !p.is_visible().unwrap_or(false) {
                animate_pill(app, true);
            }
        }
        None => create_pill(app, true),
    }
}

/// Cmd/Ctrl+Shift+F — hide/show (not destroy) so the pill reappears instantly.
fn toggle_pill(app: &AppHandle) {
    match app.get_webview_window("pill") {
        Some(p) => {
            if p.is_visible().unwrap_or(false) {
                animate_pill(app, false);
            } else {
                animate_pill(app, true);
            }
        }
        None => create_pill(app, true),
    }
}

// ---- Quick task (OS-wide "Create task") ---------------------------------------
// The web app owns the setting; the shell only registers the keys. A press brings the main
// window forward and asks the web app to open its full create-task form (the one the "n"
// shortcut opens). See docs/desktop-quick-task.md in the Gitterdone repo.

/// A quick-task shortcut was pressed: bring the main window forward and tell the web app to open
/// its full create-task form (page.tsx listens for "gd-new-task").
fn show_quick_task(app: &AppHandle) {
    if let Some(m) = app.get_webview_window("main") {
        let _ = m.unminimize();
        let _ = m.show();
        let _ = m.set_focus();
        let _ = m.eval("window.dispatchEvent(new CustomEvent('gd-new-task', { detail: { title: '' } }));");
    }
}

/// Is `shortcut` one of the registered quick-task shortcuts?
fn is_quick_task_shortcut(app: &AppHandle, shortcut: &Shortcut) -> bool {
    app.state::<AppState>()
        .quick_shortcuts
        .lock()
        .unwrap()
        .iter()
        .flatten()
        .any(|s| s == shortcut)
}

/// Make the registered quick-task shortcuts equal to `wanted` (slot by slot; "" or an unusable
/// value leaves a slot empty). A slot whose new keys the OS refuses (another app owns them)
/// keeps what it had, and the refusal is logged.
fn set_quick_task_shortcuts(app: &AppHandle, wanted: &[String], seq: u64) {
    log_line(app, &format!("[quick-task] shell asked for {} shortcut(s)", wanted.len()));
    let pill: Option<Shortcut> = PILL_SHORTCUT.parse().ok();
    let mut want: [Option<Shortcut>; security::QUICK_TASK_SLOTS] = Default::default();
    for (slot, value) in wanted.iter().take(security::QUICK_TASK_SLOTS).enumerate() {
        if value.is_empty() {
            continue;
        }
        let parsed = security::quick_task_accelerator(value).and_then(|a| a.parse::<Shortcut>().ok());
        match parsed {
            Some(s) if Some(s) != pill && !want.contains(&Some(s)) => want[slot] = Some(s),
            _ => log_line(app, "[quick-task] shortcut ignored: not usable or already taken here"),
        }
    }
    let gs = app.global_shortcut();
    let state = app.state::<AppState>();
    let mut current = state.quick_shortcuts.lock().unwrap();
    // Calls run on their own threads and can reach this lock out of order; only the newest applies.
    if state.quick_seq.load(std::sync::atomic::Ordering::SeqCst) != seq {
        return;
    }
    let mut next: [Option<Shortcut>; security::QUICK_TASK_SLOTS] = Default::default();
    for slot in 0..security::QUICK_TASK_SLOTS {
        if let Some(s) = want[slot] {
            if current.contains(&Some(s)) || gs.register(s).is_ok() {
                next[slot] = Some(s);
            } else {
                log_line(app, "[quick-task] the OS refused a shortcut; keeping the previous one");
                next[slot] = current[slot];
            }
        }
    }
    for old in current.iter().flatten() {
        if !next.contains(&Some(*old)) {
            let _ = gs.unregister(*old);
        }
    }
    *current = next;
    log_line(app, &format!("[quick-task] registered {} shortcut(s)", current.iter().flatten().count()));
}

// ---- Auto-update -------------------------------------------------------------
fn check_for_update(app: &AppHandle) {
    let updater = match app.updater_builder().timeout(Duration::from_secs(60)).build() {
        Ok(u) => u,
        Err(_) => return,
    };
    if let Ok(Some(update)) = tauri::async_runtime::block_on(updater.check()) {
        if app.state::<AppState>().pending_update.offer(update) {
            // An update is available; downloading and installation require a click.
            let _ = app.emit_to("main", "gd-update-ready", ());
        }
    }
}

// ---- Commands (called from the injected bridge via window.__TAURI__) ---------
fn authorize(window: &WebviewWindow, command: &str) -> Result<(), String> {
    let url = window.url().map_err(|_| "Cannot verify the requesting window.".to_string())?;
    if security::command_allowed(window.label(), &url, command) {
        Ok(())
    } else {
        Err("This window cannot use that desktop action.".to_string())
    }
}

fn open_external(app: &AppHandle, url: &Url) {
    if security::allow_external(url) {
        let _ = app.opener().open_url(url.as_str(), None::<&str>);
    }
}

fn navigation(app: &AppHandle, url: &Url) -> bool {
    if security::allow_navigation(url) {
        true
    } else {
        open_external(app, url);
        false
    }
}

#[tauri::command]
async fn gd_focus_started(app: AppHandle, window: WebviewWindow, task_id: String) -> Result<(), String> {
    authorize(&window, "gd_focus_started")?;
    let _ = task_id;
    log_line(&app, "[pill] focus started");
    show_pill(&app);
    Ok(())
}

#[tauri::command]
fn gd_app_ready(app: AppHandle, window: WebviewWindow) -> Result<(), String> {
    authorize(&window, "gd_app_ready")?;
    request_finish_splash(&app);
    Ok(())
}

#[tauri::command]
fn gd_log(app: AppHandle, window: WebviewWindow, msg: String) -> Result<(), String> {
    authorize(&window, "gd_log")?;
    log_line(&app, &msg);
    Ok(())
}

// Unread notifications on the app icon, like Slack: the number on the macOS Dock,
// a red dot with the number on the Windows taskbar button. Zero clears it.
#[tauri::command]
fn gd_set_badge(window: WebviewWindow, count: u32) -> Result<(), String> {
    authorize(&window, "gd_set_badge")?;
    let count = count.min(badge::MAX_COUNT);
    #[cfg(windows)]
    {
        let overlay = (count > 0).then(|| {
            tauri::image::Image::new_owned(badge::overlay_rgba(count), badge::OVERLAY_SIZE, badge::OVERLAY_SIZE)
        });
        window.set_overlay_icon(overlay).map_err(|e| e.to_string())
    }
    #[cfg(not(windows))]
    {
        window
            .set_badge_count((count > 0).then_some(i64::from(count)))
            .map_err(|e| e.to_string())
    }
}

// The page's notifications on macOS (see notify.rs). Elsewhere the webview shows its own and the bridge
// never calls these.
#[tauri::command]
async fn gd_notification_permission(window: WebviewWindow) -> Result<&'static str, String> {
    authorize(&window, "gd_notification_permission")?;
    #[cfg(target_os = "macos")]
    return Ok(notify::permission().await);
    #[cfg(not(target_os = "macos"))]
    Err("unsupported".to_string())
}

#[tauri::command]
async fn gd_request_notifications(window: WebviewWindow) -> Result<&'static str, String> {
    authorize(&window, "gd_request_notifications")?;
    #[cfg(target_os = "macos")]
    return Ok(notify::request().await);
    #[cfg(not(target_os = "macos"))]
    Err("unsupported".to_string())
}

#[tauri::command]
async fn gd_notify(window: WebviewWindow, tag: String, title: String, body: String) -> Result<(), String> {
    authorize(&window, "gd_notify")?;
    #[cfg(target_os = "macos")]
    {
        let (tag, title, body) = security::notification_text(&tag, &title, &body).ok_or("Invalid notification.")?;
        notify::show(tag, title, body).await
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (tag, title, body);
        Err("unsupported".to_string())
    }
}

#[tauri::command]
fn gd_close_notification(window: WebviewWindow, tag: String) -> Result<(), String> {
    authorize(&window, "gd_close_notification")?;
    #[cfg(target_os = "macos")]
    notify::close(&tag);
    #[cfg(not(target_os = "macos"))]
    let _ = tag;
    Ok(())
}

/// Apple's push token for this Mac (see push.rs), asking for permission the first time; null when there is
/// none. The same answer as the iOS app gives its page.
#[tauri::command]
async fn gd_push_register(app: AppHandle, window: WebviewWindow) -> Result<Option<serde_json::Value>, String> {
    authorize(&window, "gd_push_register")?;
    #[cfg(target_os = "macos")]
    {
        if notify::request().await != "granted" {
            return Ok(None);
        }
        let environment = if cfg!(debug_assertions) { "sandbox" } else { "production" };
        Ok(push::register(&app).await.map(|token| serde_json::json!({ "token": token, "environment": environment })))
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = app;
        Ok(None)
    }
}

#[tauri::command]
fn gd_push_unregister(app: AppHandle, window: WebviewWindow) -> Result<(), String> {
    authorize(&window, "gd_push_unregister")?;
    #[cfg(target_os = "macos")]
    push::unregister(&app);
    #[cfg(not(target_os = "macos"))]
    let _ = app;
    Ok(())
}

/// What a clicked push opens, once.
#[tauri::command]
fn gd_push_take_open(window: WebviewWindow) -> Result<Option<serde_json::Value>, String> {
    authorize(&window, "gd_push_take_open")?;
    #[cfg(target_os = "macos")]
    return Ok(push::take_open().map(|target| serde_json::json!(target)));
    #[cfg(not(target_os = "macos"))]
    Ok(None)
}

// The OS-wide "Create task" shortcuts, replaced as a whole each time ("" leaves a slot empty).
#[tauri::command]
fn gd_set_quick_task_shortcuts(app: AppHandle, window: WebviewWindow, accelerators: Vec<String>) -> Result<(), String> {
    authorize(&window, "gd_set_quick_task_shortcuts")?;
    if accelerators.len() > security::QUICK_TASK_SLOTS {
        return Err("Too many shortcuts.".to_string());
    }
    // Registering talks to the OS; keep it off the webview's IPC thread.
    let seq = app.state::<AppState>().quick_seq.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
    std::thread::spawn(move || set_quick_task_shortcuts(&app, &accelerators, seq));
    Ok(())
}

#[tauri::command]
fn gd_open_task(app: AppHandle, window: WebviewWindow, task_id: String) -> Result<(), String> {
    authorize(&window, "gd_open_task")?;
    let target = security::task_url(&task_id).map_err(str::to_owned)?;
    if let Some(m) = app.get_webview_window("main") {
        let _ = m.show();
        let _ = m.set_focus();
        let _ = m.navigate(target);
    }
    Ok(())
}

/// Resize the pill, keeping its current bottom-center fixed so it grows upward.
#[tauri::command]
fn gd_resize_pill(app: AppHandle, window: WebviewWindow, width: f64, height: f64) -> Result<(), String> {
    authorize(&window, "gd_resize_pill")?;
    if !width.is_finite() || !height.is_finite() { return Err("Invalid window size.".to_string()); }
    let pill = match app.get_webview_window("pill") {
        Some(p) => p,
        None => return Ok(()),
    };
    let scale = pill.scale_factor().unwrap_or(1.0);
    let w = width.clamp(160.0, 900.0) * scale;
    let h = height.clamp(40.0, 600.0) * scale;
    let (pos, size) = match (pill.outer_position(), pill.outer_size()) {
        (Ok(p), Ok(s)) => (p, s),
        _ => return Ok(()),
    };
    let center_x = pos.x as f64 + size.width as f64 / 2.0;
    let bottom_y = pos.y as f64 + size.height as f64;
    let _ = pill.set_size(PhysicalSize::new(w as u32, h as u32));
    let _ = pill.set_position(PhysicalPosition::new(
        (center_x - w / 2.0) as i32,
        (bottom_y - h) as i32,
    ));
    Ok(())
}

/// Move the pill by a pointer delta (CSS px → physical).
#[tauri::command]
fn gd_move_pill(app: AppHandle, window: WebviewWindow, dx: f64, dy: f64) -> Result<(), String> {
    authorize(&window, "gd_move_pill")?;
    if !dx.is_finite() || !dy.is_finite() { return Err("Invalid window position.".to_string()); }
    let pill = match app.get_webview_window("pill") {
        Some(p) => p,
        None => return Ok(()),
    };
    let scale = pill.scale_factor().unwrap_or(1.0);
    if let Ok(pos) = pill.outer_position() {
        let _ = pill.set_position(PhysicalPosition::new(
            pos.x.saturating_add((dx.clamp(-4096.0, 4096.0) * scale) as i32),
            pos.y.saturating_add((dy.clamp(-4096.0, 4096.0) * scale) as i32),
        ));
    }
    Ok(())
}

#[tauri::command]
fn gd_set_anim(app: AppHandle, window: WebviewWindow, ms: f64, ease: String) -> Result<(), String> {
    authorize(&window, "gd_set_anim")?;
    let state = app.state::<AppState>();
    let mut g = state.pill_anim.lock().unwrap();
    if ms.is_finite() && ms > 0.0 {
        g.0 = ms;
    }
    if ease == "io" || ease == "out" {
        g.1 = ease;
    }
    Ok(())
}

#[tauri::command]
async fn gd_quit_and_install(app: AppHandle, window: WebviewWindow) -> Result<(), String> {
    authorize(&window, "gd_quit_and_install")?;
    let update = app.state::<AppState>().pending_update.begin().map_err(str::to_owned)?;
    app.state::<AppState>().quitting.store(true, Ordering::SeqCst);
    match update.download_and_install(|_, _| {}, || {}).await {
        Ok(()) => app.restart(),
        Err(_) => {
            let state = app.state::<AppState>();
            state.quitting.store(false, Ordering::SeqCst);
            state.pending_update.failed();
            Err("The update could not be installed. Your current app is still running.".to_string())
        }
    }
}

// ---- Setup -------------------------------------------------------------------
fn setup(app: &AppHandle) -> Result<(), Box<dyn std::error::Error>> {
    // OS web-permission prompts remain managed by WKWebView/WebView2.
    let main_url = security::trusted_app_url(&app_url())?;
    let (sw, sh, sx, sy) = primary_logical(app);

    // Branded splash — a frameless, transparent, dark card the same size/position
    // as the main window, shown immediately (local file, paints instantly) so the
    // user never sees a blank or white window while the web app loads.
    *app.state::<AppState>().splash_shown_at.lock().unwrap() = Instant::now();
    let _ = WebviewWindowBuilder::new(app, "splash", WebviewUrl::App("splash.html".into()))
        .inner_size(1280.0, 860.0)
        .position(sx + (sw - 1280.0) / 2.0, sy + (sh - 860.0) / 2.0)
        .decorations(false)
        .transparent(true)
        .shadow(false)
        .resizable(false)
        .skip_taskbar(true)
        .always_on_top(true)
        .focused(true)
        .build()?;

    // Main window — loads the live app, hidden until the splash is dismissed.
    #[cfg(target_os = "macos")]
    let notifications = {
        push::install();
        notify::install(app);
        notify::permission_at_launch()
    };
    #[cfg(not(target_os = "macos"))]
    let notifications = "";
    #[cfg(target_os = "macos")]
    let passkeys = passkeys::available();
    #[cfg(not(target_os = "macos"))]
    let passkeys = false;
    let main_script = format!(
        "window.__GD_SHELL_VERSION__={:?};\nwindow.__GD_NOTIFICATIONS__={:?};\nwindow.__GD_PASSKEYS__={};\n{}",
        app.package_info().version.to_string(),
        notifications,
        passkeys,
        include_str!("../scripts/main-bridge.js")
    );
    let nav_app = app.clone();
    let popup_app = app.clone();
    let builder = WebviewWindowBuilder::new(app, "main", WebviewUrl::External(main_url))
        .title("Gitterdone")
        .inner_size(1280.0, 860.0)
        .min_inner_size(480.0, 640.0)
        .visible(false)
        .initialization_script(&main_script)
        .on_navigation(move |url| navigation(&nav_app, url))
        .on_new_window(move |url, _| {
            open_external(&popup_app, &url);
            tauri::webview::NewWindowResponse::Deny
        })
        .on_page_load(|webview, payload| {
            if matches!(payload.event(), tauri::webview::PageLoadEvent::Finished) {
                webview
                    .app_handle()
                    .state::<AppState>()
                    .main_loaded
                    .store(true, Ordering::SeqCst);
            }
        });
    #[cfg(target_os = "macos")]
    let builder = {
        // Hide the title bar; let the dark content run to the top edge with the
        // traffic-light buttons floating over it (Electron's 'hiddenInset').
        builder
            .title_bar_style(TitleBarStyle::Overlay)
            .hidden_title(true)
    };
    let main = builder.build()?;

    // Keep-warm on macOS: closing the window hides it (app + loaded page stay in
    // memory) so reopening from the Dock is instant. A real quit sets `quitting`.
    let evt_app = app.clone();
    main.on_window_event(move |event| {
        #[cfg(not(target_os = "macos"))]
        if matches!(event, WindowEvent::Destroyed) {
            // The preloaded, hidden pill must not keep a closed Windows app alive.
            evt_app.exit(0);
        }
        if let WindowEvent::CloseRequested { api, .. } = event {
            #[cfg(target_os = "macos")]
            if !evt_app.state::<AppState>().quitting.load(Ordering::SeqCst) {
                api.prevent_close();
                if let Some(m) = evt_app.get_webview_window("main") {
                    let _ = m.hide();
                }
            }
            let _ = api;
        }
    });

    // Preload the pill HIDDEN shortly after launch so it's laid out before it's
    // ever surfaced — the toggle shortcut then just slides it in instantly.
    spawn_delayed(app, 2500, |app| {
        if app.get_webview_window("pill").is_none() {
            create_pill(app, false);
        }
    });

    // Self-heal: if the app never finishes loading within 10s (e.g. a broken
    // cached bundle), reload once. (The Electron shell also cleared the service
    // worker + cache here; see MIGRATION.md for that gap.)
    spawn_delayed(app, 10_000, |app| {
        let st = app.state::<AppState>();
        if !st.main_loaded.load(Ordering::SeqCst) && !st.splash_removed.load(Ordering::SeqCst) {
            reload_main(app);
        }
    });

    // Absolute cap so the splash can never get permanently stuck.
    spawn_delayed(app, 25_000, finish_splash);

    // Auto-update: check on launch and every 6h (packaged builds only).
    if !cfg!(debug_assertions) {
        let app = app.clone();
        std::thread::spawn(move || loop {
            check_for_update(&app);
            std::thread::sleep(Duration::from_secs(6 * 60 * 60));
        });
    }

    // Sleep/wake watchdog: after the machine wakes, the page is often blank (the
    // connection died while asleep). A large wall-clock gap between ticks means we
    // slept — reload so the user never has to. (Replaces powerMonitor 'resume'.)
    let wd_app = app.clone();
    std::thread::spawn(move || loop {
        std::thread::sleep(Duration::from_secs(5));
        let gap = {
            let state = wd_app.state::<AppState>();
            let mut last = state.last_tick.lock().unwrap();
            let gap = last.elapsed();
            *last = Instant::now();
            gap
        };
        if gap > Duration::from_secs(60) {
            reload_main(&wd_app);
        }
    });

    Ok(())
}

/// Run `f` on a cloned AppHandle after `ms` milliseconds.
fn spawn_delayed(app: &AppHandle, ms: u64, f: fn(&AppHandle)) {
    let app = app.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(ms));
        f(&app);
    });
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let global_shortcut = tauri_plugin_global_shortcut::Builder::new()
        .with_shortcuts(["CommandOrControl+Shift+F"])
        .expect("valid focus-pill shortcut")
        .with_handler(|app, shortcut, event| {
            if event.state == ShortcutState::Pressed {
                // First use can create a webview. Do not block the native event
                // callback while Windows waits for that window to be created.
                // The lookup takes the quick-task lock, which is held while registering with the OS,
                // so it also stays off this callback.
                let app = app.clone();
                let shortcut = *shortcut;
                std::thread::spawn(move || {
                    if is_quick_task_shortcut(&app, &shortcut) {
                        show_quick_task(&app);
                    } else {
                        toggle_pill(&app);
                    }
                });
            }
        })
        .build();

    tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(global_shortcut)
        .manage(AppState::new())
        .invoke_handler(tauri::generate_handler![
            gd_focus_started,
            gd_app_ready,
            gd_log,
            gd_set_badge,
            gd_set_quick_task_shortcuts,
            gd_open_task,
            gd_resize_pill,
            gd_move_pill,
            gd_set_anim,
            gd_quit_and_install,
            gd_notification_permission,
            gd_request_notifications,
            gd_notify,
            gd_close_notification,
            gd_push_register,
            gd_push_unregister,
            gd_push_take_open,
        ])
        .setup(|app| {
            setup(app.handle())?;
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("error while building the Gitterdone shell")
        .run(|app, event| {
            // Dock reopen (macOS): show the warm window instantly.
            #[cfg(target_os = "macos")]
            if let RunEvent::Reopen { .. } = event {
                if let Some(m) = app.get_webview_window("main") {
                    let _ = m.show();
                    let _ = m.set_focus();
                }
            }
            #[cfg(not(target_os = "macos"))]
            let _ = (app, event);
        });
}
