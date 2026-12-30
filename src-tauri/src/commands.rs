use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine;
use std::sync::{mpsc, Arc, Mutex};
#[cfg(target_os = "macos")]
use std::time::Duration;
use tauri::{
    utils::config::Color, AppHandle, Emitter, Manager, PhysicalPosition, PhysicalSize, Position,
    Size, State, WebviewUrl, WebviewWindowBuilder,
};
use tauri_plugin_autostart::ManagerExt;
use tauri_plugin_global_shortcut::{GlobalShortcutExt, ShortcutState};

use crate::app_state::SharedState;
use crate::capture;
use crate::capture_window::{self, CaptureCommand, CaptureEvent};
use crate::config::ConfigStore;
use crate::error::{AppError, AppResult};
use crate::llm_translate::LlmCheckResult;
use crate::models::{
    CaptureMode, CaptureRect, CaptureTranslatePayload, CaptureViewPayload, HistoryQuery,
    LlmConfig, OcrTextResult, OverlayPayload, SelectionPayload, TextTranslationResult,
    TranslationHistoryItem, TranslatorSettings, UpdateInfo,
};
use crate::capture_hotkey::{decide_capture_hotkey_action, CaptureHotkeyAction};
use crate::popup_shortcut::{decide_popup_shortcut_action, PopupShortcutAction};

const MAIN_WINDOW_LABEL: &str = "main";
const OVERLAY_WINDOW_LABEL: &str = "overlay";
const CAPTURE_WINDOW_LABEL: &str = "capture";
const FOCUS_TEXT_INPUT_EVENT: &str = "main:focus-text-input";
const WIN_WIDTH: f64 = 520.0;
/// Matches the main window's `minHeight`: 88px of app content on platforms
/// with a native frame, and 120px on Windows where that includes the 32px
/// custom title bar. Requests below this are clamped instead of letting a bad
/// measurement collapse the window.
#[cfg(target_os = "windows")]
const MAIN_WINDOW_MIN_HEIGHT: f64 = 120.0;
#[cfg(not(target_os = "windows"))]
const MAIN_WINDOW_MIN_HEIGHT: f64 = 88.0;
/// Default inner height of a freshly built main window. Windows draws the
/// custom title bar inside the webview, so it gets the extra 32px.
#[cfg(target_os = "windows")]
const MAIN_WINDOW_DEFAULT_HEIGHT: f64 = 432.0;
#[cfg(not(target_os = "windows"))]
const MAIN_WINDOW_DEFAULT_HEIGHT: f64 = 400.0;
/// Fallback upper bound if the current monitor geometry cannot be queried.
const MAIN_WINDOW_FALLBACK_MAX_HEIGHT: f64 = 4096.0;

/// WebView2 arguments applied to every webview on Windows.
///
/// `--disable-gpu` keeps Chromium off the hardware GPU path: on Windows the
/// only webview content is the compact translation panel and the optional
/// overlay (screen capture is a native winit window), so the dedicated GPU
/// process and its driver allocations cost more than software compositing.
/// wry's default `--disable-features` list is dropped as soon as
/// `additional_browser_args` is set, so it is repeated here.
#[cfg(target_os = "windows")]
const WEBVIEW2_ADDITIONAL_BROWSER_ARGS: &str =
    "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection --disable-gpu";

/// Applies [`WEBVIEW2_ADDITIONAL_BROWSER_ARGS`] so every webview shares the
/// same browser arguments; WebView2 only reuses an environment for webviews
/// configured identically.
fn with_webview_browser_args<'a, R: tauri::Runtime, M: Manager<R>>(
    builder: WebviewWindowBuilder<'a, R, M>,
) -> WebviewWindowBuilder<'a, R, M> {
    #[cfg(target_os = "windows")]
    {
        builder.additional_browser_args(WEBVIEW2_ADDITIONAL_BROWSER_ARGS)
    }
    #[cfg(not(target_os = "windows"))]
    {
        builder
    }
}

// ── Settings ────────────────────────────────────────────────────────────────

#[tauri::command]
pub async fn load_settings(state: State<'_, SharedState>) -> AppResult<TranslatorSettings> {
    Ok(state.settings.read().await.clone())
}

#[tauri::command]
pub async fn save_settings(
    app: AppHandle,
    state: State<'_, SharedState>,
    mut settings: TranslatorSettings,
) -> AppResult<TranslatorSettings> {
    let old = {
        let mut current = state.settings.write().await;
        settings.pin_on_top = current.pin_on_top;
        state.config_store.save_settings(&settings).await?;
        std::mem::replace(&mut *current, settings.clone())
    };

    if settings.autostart != old.autostart {
        apply_autostart(&app, settings.autostart);
    }
    if settings.hotkey != old.hotkey {
        unregister_hotkey(&app, &old.hotkey);
        apply_hotkey(&app, &settings.hotkey);
    }
    if settings.popup_shortcut != old.popup_shortcut {
        if let Some(ref old_shortcut) = old.popup_shortcut {
            unregister_hotkey(&app, old_shortcut);
        }
        if let Some(ref new_shortcut) = settings.popup_shortcut {
            apply_popup_shortcut(&app, new_shortcut);
        }
    }
    if settings.copy_hotkey != old.copy_hotkey {
        unregister_copy_hotkey(&app, &old.copy_hotkey);
        apply_copy_hotkey(&app, &settings.copy_hotkey);
    }

    Ok(settings)
}

pub fn apply_autostart(app: &AppHandle, enable: bool) {
    let manager = app.autolaunch();
    if enable {
        if let Err(e) = manager.enable() {
            tracing::warn!("autostart enable failed: {e}");
        }
    } else if let Err(e) = manager.disable() {
        tracing::warn!("autostart disable failed: {e}");
    }
}

pub fn apply_hotkey(app: &AppHandle, hotkey: &str) {
    if hotkey.is_empty() {
        return;
    }
    tracing::info!("registering global shortcut: '{hotkey}'");
    let app_clone = app.clone();
    if let Err(e) = app
        .global_shortcut()
        .on_shortcut(hotkey, move |_app, _shortcut, event| {
            if event.state == ShortcutState::Pressed {
                let app2 = app_clone.clone();
                tauri::async_runtime::spawn(async move {
                    let state: State<'_, SharedState> = app2.state();
                    let _ = crate::commands::toggle_capture(app2.clone(), state, CaptureMode::Translate).await;
                });
            }
        })
    {
        tracing::warn!("global shortcut register failed for '{hotkey}': {e}");
    }
}

fn unregister_hotkey(app: &AppHandle, hotkey: &str) {
    if hotkey.is_empty() {
        return;
    }
    if let Err(e) = app.global_shortcut().unregister(hotkey) {
        tracing::warn!("global shortcut unregister failed for '{hotkey}': {e}");
    }
}

pub fn apply_popup_shortcut(app: &AppHandle, shortcut: &str) {
    if shortcut.is_empty() {
        return;
    }
    tracing::info!("registering popup shortcut: '{shortcut}'");
    let app_clone = app.clone();
    if let Err(e) = app
        .global_shortcut()
        .on_shortcut(shortcut, move |_app, _shortcut, event| {
            if event.state == ShortcutState::Pressed {
                let app2 = app_clone.clone();
                tauri::async_runtime::spawn(async move {
                    if let Err(error) = toggle_main_window_from_popup_shortcut(&app2) {
                        tracing::warn!("切换主窗口失败：{error}");
                    }
                });
            }
        })
    {
        tracing::warn!("popup shortcut register failed for '{shortcut}': {e}");
    }
}

pub fn apply_copy_hotkey(app: &AppHandle, hotkey: &str) {
    if hotkey.is_empty() {
        return;
    }
    tracing::info!("registering copy shortcut: '{hotkey}'");
    let app_clone = app.clone();
    if let Err(e) = app
        .global_shortcut()
        .on_shortcut(hotkey, move |_app, _shortcut, event| {
            if event.state == ShortcutState::Pressed {
                let app2 = app_clone.clone();
                tauri::async_runtime::spawn(async move {
                    let state: State<'_, SharedState> = app2.state();
                    let _ = crate::commands::toggle_capture(app2.clone(), state, CaptureMode::CopyText).await;
                });
            }
        })
    {
        tracing::warn!("copy shortcut register failed for '{hotkey}': {e}");
    }
}

fn unregister_copy_hotkey(app: &AppHandle, hotkey: &str) {
    if hotkey.is_empty() {
        return;
    }
    if let Err(e) = app.global_shortcut().unregister(hotkey) {
        tracing::warn!("copy shortcut unregister failed for '{hotkey}': {e}");
    }
}

// ── History ─────────────────────────────────────────────────────────────────

#[tauri::command]
pub async fn list_history(
    state: State<'_, SharedState>,
    query: Option<HistoryQuery>,
) -> AppResult<Vec<TranslationHistoryItem>> {
    let mut items = state.config_store.load_history().await?;
    items.sort_by(|a, b| b.created_at.cmp(&a.created_at));
    if let Some(query) = query {
        if let Some(limit) = query.limit {
            items.truncate(limit);
        }
    }
    Ok(items)
}

#[tauri::command]
pub async fn clear_history(state: State<'_, SharedState>) -> AppResult<()> {
    state.config_store.save_history(&[]).await
}

// ── Text translation ─────────────────────────────────────────────────────────

#[tauri::command]
pub async fn translate_text(
    state: State<'_, SharedState>,
    text: String,
    from_lang: String,
    to_lang: String,
) -> AppResult<TextTranslationResult> {
    let (engine, llm_config, proxy_url) = {
        let settings = state.settings.read().await;
        let proxy_url = match settings.proxy_mode {
            crate::models::ProxyMode::None => None,
            crate::models::ProxyMode::System => crate::builtin_translate::system_proxy_url(),
            crate::models::ProxyMode::Custom => {
                crate::builtin_translate::normalize_proxy(&settings.custom_proxy)
            }
        };
        (
            settings.text_translate_engine,
            settings.llm_config.clone(),
            proxy_url,
        )
    };
    state
        .text_translator
        .translate(
            &text,
            &from_lang,
            &to_lang,
            engine,
            &llm_config,
            proxy_url.as_deref(),
        )
        .await
}

#[tauri::command]
pub async fn test_llm_connection(
    state: State<'_, SharedState>,
    config: LlmConfig,
) -> AppResult<LlmCheckResult> {
    Ok(state.text_translator.test_llm_connection(&config).await)
}

// ── Update check ────────────────────────────────────────────────────────────

/// 上游 Releases 的最新版本。查不到（离线 / 403 限流 / 非 2xx）就回 None，
/// 前端按「这次查不了」处理，不把它当错误弹出来。
const RELEASE_API: &str = "https://api.github.com/repos/yunus0906/Glance/releases/latest";
/// 要打开的地址是编译期常量：`open_release_page` 不收参数，前端能影响的只有
/// 「要不要打开」这一件事，响应里的 html_url 也不参与拼装（仓库改名或迁移会让
/// 那条静默失效，但把外部字符串交给进程去打开这件事本身就不该做）。
const RELEASE_PAGE_URL: &str = "https://github.com/yunus0906/Glance/releases/latest";
/// 连不上要早点失败，但整次请求给宽一点：github.com 在国内往往要过代理，
/// 冷启动时 DNS + TLS 加代理握手十来秒是常见的，卡 10s 会把「能查到」误判成查不到。
const UPDATE_CONNECT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(8);
const UPDATE_CHECK_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(20);
/// 分段读超时：整体 20s 是兜底，代理半死不活时靠它早点放弃，别让连接挂着不放。
const UPDATE_READ_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);
const UPDATE_NOTES_LIMIT: usize = 600;
const UPDATE_TAG_MAX_LEN: usize = 64;

/// 把 API 返回的 tag_name 收敛成可比较的版本号：只放行 `v?数字.数字[.数字…]`
/// 后面跟一个 `-预发布` 或 `+构建元数据` 的形状，后缀字符集限 `[0-9A-Za-z.-]`。
/// 这个字符集里没有任何会被 shell 或 URL 解析器当断句的字符（空格 & | < > ^ " % 反引号
/// 都不在内），所以校验过的 tag 之外不存在别的东西能进入「打开」那条路。
/// 不合规一律 None（当这次查不了，不猜）。
fn normalize_release_tag(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let body = trimmed
        .strip_prefix('v')
        .or_else(|| trimmed.strip_prefix('V'))
        .unwrap_or(trimmed);
    if body.is_empty() || body.len() > UPDATE_TAG_MAX_LEN {
        return None;
    }
    // 号段：至少两段纯数字（0.2 这种历史上出现过），且不能有空段。
    let (head, suffix) = match body.find(['-', '+']) {
        Some(index) => (&body[..index], Some(&body[index..])),
        None => (body, None),
    };
    let segments: Vec<&str> = head.split('.').collect();
    if segments.len() < 2 || segments.iter().any(|s| s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit())) {
        return None;
    }
    // 后缀：以 - 或 + 开头，之后只允许字母数字和 . -
    if let Some(suffix) = suffix {
        if suffix.len() < 2
            || !suffix
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-' || b == b'+')
        {
            return None;
        }
    }
    Some(body.to_ascii_lowercase())
}

/// 查一次 GitHub 上的最新 Release。代理跟翻译请求走同一套设置
/// （ProxyMode::System / Custom），国内直连不上 GitHub 的用户不至于卡在这里。
#[tauri::command]
pub async fn check_update(
    app: AppHandle,
    state: State<'_, SharedState>,
) -> AppResult<Option<UpdateInfo>> {
    let proxy_url = {
        let settings = state.settings.read().await;
        match settings.proxy_mode {
            crate::models::ProxyMode::None => None,
            crate::models::ProxyMode::System => crate::builtin_translate::system_proxy_url(),
            crate::models::ProxyMode::Custom => {
                crate::builtin_translate::normalize_proxy(&settings.custom_proxy)
            }
        }
    };

    let mut builder = reqwest::Client::builder()
        .connect_timeout(UPDATE_CONNECT_TIMEOUT)
        .timeout(UPDATE_CHECK_TIMEOUT)
        .read_timeout(UPDATE_READ_TIMEOUT);
    builder = match proxy_url {
        Some(url) => match reqwest::Proxy::all(&url) {
            Ok(proxy) => builder.proxy(proxy),
            // 代理串合不成一个合法 proxy 就当这次查不了：不回退成直连，
            // 免得给用户「走了代理」的错觉，也免得国内直连必挂时白等一轮超时。
            Err(_) => return Ok(None),
        },
        None => builder.no_proxy(),
    };
    // 构建失败就放弃这一次。不能回退到 `Client::new()`：那是个没有 connect/read/整体
    // 超时、也不带代理的客户端，上面那三个时间上限会全部失效；而且它内部是
    // `ClientBuilder::new().build().expect("Client::new()")`，真到了建不起来的时候
    // 这里会从「降级」变成 panic。
    let client = match builder.build() {
        Ok(client) => client,
        Err(_) => return Ok(None),
    };

    let response = match client
        .get(RELEASE_API)
        // GitHub 的 API 没有 User-Agent 会直接 403。
        .header("User-Agent", "Glance")
        .header("Accept", "application/vnd.github+json")
        .send()
        .await
    {
        Ok(response) => response,
        Err(_) => return Ok(None),
    };
    if !response.status().is_success() {
        return Ok(None);
    }
    let payload: serde_json::Value = match response.json().await {
        Ok(payload) => payload,
        Err(_) => return Ok(None),
    };

    // tag_name 是唯一从外面进来的字符串，先过白名单；地址不用它拼（见 RELEASE_PAGE_URL）。
    let latest = match normalize_release_tag(
        payload.get("tag_name").and_then(|value| value.as_str()).unwrap_or(""),
    ) {
        Some(tag) => tag,
        None => return Ok(None),
    };
    let notes = payload
        .get("body")
        .and_then(|value| value.as_str())
        .unwrap_or("")
        .chars()
        .take(UPDATE_NOTES_LIMIT)
        .collect::<String>();
    let published_at = payload
        .get("published_at")
        .and_then(|value| value.as_str())
        .unwrap_or("")
        .to_string();

    Ok(Some(UpdateInfo {
        latest,
        current: app.package_info().version.to_string(),
        notes,
        published_at,
    }))
}

/// 用系统默认浏览器打开本仓库的发布页。不收任何参数：要打开的是编译期常量，
/// 前端与 API 响应都改不了它。
#[tauri::command]
pub async fn open_release_page() -> AppResult<()> {
    open_in_browser(RELEASE_PAGE_URL)
        .map_err(|err| AppError::Api(format!("failed to open the release page: {err}")))
}

/// 打开一个 URL。三个平台都不经过 shell：Windows 上原先那套 `cmd /C start "" <url>`
/// 的引号是 cmd 自己的规则，Rust 的参数转义是按 MSVC argv 做的，两套对不上——
/// 不含空格的参数 Rust 根本不加引号，`&` `|` `>` `%VAR%` 会被 cmd 当断句和展开；
/// 带引号的参数里再塞一个 `"` 还能把引号状态翻回来。走 rundll32 的
/// FileProtocolHandler 是同一个「按默认程序打开」入口，但没有 shell 解析器这一步。
fn open_in_browser(url: &str) -> std::io::Result<()> {
    #[cfg(target_os = "windows")]
    {
        std::process::Command::new("rundll32.exe")
            .args(["url.dll,FileProtocolHandler", url])
            .spawn()
            .map(|_| ())
    }
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open").arg(url).spawn().map(|_| ())
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        std::process::Command::new("xdg-open").arg(url).spawn().map(|_| ())
    }
}

// ── Window ──────────────────────────────────────────────────────────────────

/// Geometry remembered across close-to-tray, so reopening the window (which
/// rebuilds its webview) keeps the size, position and maximized state the user
/// left it in.
#[derive(Clone, Copy)]
struct MainWindowGeometry {
    size: Option<PhysicalSize<u32>>,
    position: Option<PhysicalPosition<i32>>,
    maximized: bool,
}

static MAIN_WINDOW_GEOMETRY: Mutex<Option<MainWindowGeometry>> = Mutex::new(None);
/// Serializes on-demand window creation so two triggers (tray click plus a
/// second launch) cannot race to register the same window label.
static MAIN_WINDOW_CREATION: Mutex<()> = Mutex::new(());

pub fn main_window(app: &AppHandle) -> tauri::Result<tauri::WebviewWindow> {
    app.get_webview_window(MAIN_WINDOW_LABEL)
        .ok_or(tauri::Error::WindowNotFound)
}

/// Returns the main window, building it when it was destroyed on close to the
/// tray. The webview only exists while the window is open, so anything that
/// shows the window from outside (tray, global shortcuts, second launch) has
/// to go through this instead of [`main_window`].
pub fn ensure_main_window(app: &AppHandle) -> tauri::Result<tauri::WebviewWindow> {
    let _guard = MAIN_WINDOW_CREATION
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(window) = app.get_webview_window(MAIN_WINDOW_LABEL) {
        return Ok(window);
    }

    let builder = WebviewWindowBuilder::new(
        app,
        MAIN_WINDOW_LABEL,
        WebviewUrl::App("index.html".into()),
    )
    .title("Glance")
    .inner_size(WIN_WIDTH, MAIN_WINDOW_DEFAULT_HEIGHT)
    .min_inner_size(320.0, MAIN_WINDOW_MIN_HEIGHT)
    .resizable(true)
    .decorations(cfg!(not(target_os = "windows")))
    .shadow(true)
    .background_color(Color(0xF3, 0xF4, 0xF6, 0xFF))
    .center()
    .visible(false);
    let window = with_webview_browser_args(builder).build()?;

    restore_main_window_state(app, &window);
    attach_main_window_close_handler(app, &window);
    Ok(window)
}

fn restore_main_window_state(app: &AppHandle, window: &tauri::WebviewWindow) {
    let pinned = app
        .try_state::<SharedState>()
        .and_then(|state| state.settings.try_read().ok().map(|settings| settings.pin_on_top))
        .unwrap_or(false);
    if pinned {
        if let Err(error) = window.set_always_on_top(true) {
            tracing::warn!("恢复窗口置顶失败：{error}");
            if let Some(state) = app.try_state::<SharedState>() {
                if let Ok(mut settings) = state.settings.try_write() {
                    settings.pin_on_top = false;
                }
            }
        }
    }

    let saved = MAIN_WINDOW_GEOMETRY
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .as_ref()
        .copied();
    let Some(saved) = saved else {
        return;
    };

    if let Some(size) = saved.size {
        let _ = window.set_size(Size::Physical(size));
    }
    if let Some(position) = saved.position {
        if position_reaches_any_monitor(window, position) {
            let _ = window.set_position(Position::Physical(position));
        }
    }
    if saved.maximized {
        let _ = window.maximize();
    }
}

/// Saved coordinates can point at a monitor that no longer exists; only restore
/// them when the title bar strip would still land on a current monitor.
fn position_reaches_any_monitor(
    window: &tauri::WebviewWindow,
    position: PhysicalPosition<i32>,
) -> bool {
    let Ok(monitors) = window.available_monitors() else {
        return false;
    };
    monitors.iter().any(|monitor| {
        let origin = monitor.position();
        let size = monitor.size();
        let right = origin.x.saturating_add(size.width as i32);
        let bottom = origin.y.saturating_add(size.height as i32);
        position.x.saturating_add(80) > origin.x
            && position.x < right
            && position.y.saturating_add(32) > origin.y
            && position.y < bottom
    })
}

fn attach_main_window_close_handler(app: &AppHandle, window: &tauri::WebviewWindow) {
    let app_handle = app.clone();
    window.on_window_event(move |event| {
        if let tauri::WindowEvent::CloseRequested { api, .. } = event {
            api.prevent_close();
            let app_handle = app_handle.clone();
            // Tearing the window down from inside its own close event would
            // free the window whose event is still being dispatched; defer it.
            tauri::async_runtime::spawn(async move {
                hide_main_window_to_background(&app_handle);
            });
        }
    });
}

/// Sends the main window to the tray: remembers its geometry and destroys the
/// window (and with it the WebView2 processes) instead of merely hiding it.
pub fn hide_main_window_to_background(app: &AppHandle) {
    if let Some(window) = app.get_webview_window(MAIN_WINDOW_LABEL) {
        remember_main_window_geometry(&window);
        if let Err(error) = window.destroy() {
            tracing::warn!("销毁主窗口失败：{error}");
            let _ = window.hide();
        }
    }
    #[cfg(target_os = "macos")]
    let _ = app.set_dock_visibility(false);
    note_main_window_shown(app, false);
    if let Some(state) = app.try_state::<SharedState>() {
        // A queued focus request belongs to the window being torn down.
        state.set_focus_input_pending(false);
    }
}

fn remember_main_window_geometry(window: &tauri::WebviewWindow) {
    let mut slot = MAIN_WINDOW_GEOMETRY
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let maximized = window.is_maximized().unwrap_or(false);
    let minimized = window.is_minimized().unwrap_or(false);
    if maximized {
        // Keep the last normal bounds so unmaximizing after reopening still
        // returns to the size the user chose earlier.
        let previous = (*slot).unwrap_or(MainWindowGeometry {
            size: None,
            position: None,
            maximized: false,
        });
        *slot = Some(MainWindowGeometry {
            maximized: true,
            ..previous
        });
    } else if !minimized {
        *slot = Some(MainWindowGeometry {
            size: window.inner_size().ok(),
            position: window.outer_position().ok(),
            maximized: false,
        });
    }
}

/// Start a capture-translate session from outside the command module (e.g. tray menu).
pub fn start_capture_translate(app: &AppHandle) {
    let app_clone = app.clone();
    tauri::async_runtime::spawn(async move {
        let state: State<'_, SharedState> = app_clone.state();
        let _ = begin_capture_with_mode(app_clone.clone(), state, CaptureMode::Translate).await;
    });
}

/// 主窗口置顶开关。
#[tauri::command]
pub async fn set_pin_on_top(
    app: AppHandle,
    state: State<'_, SharedState>,
    pinned: bool,
) -> AppResult<()> {
    let window = main_window(&app)?;
    let mut current = state.settings.write().await;
    update_pin(&mut current, &state.config_store, pinned, |enabled| {
        window.set_always_on_top(enabled)
    })
    .await
}

async fn update_pin(
    current: &mut TranslatorSettings,
    store: &ConfigStore,
    pinned: bool,
    apply: impl Fn(bool) -> tauri::Result<()>,
) -> AppResult<()> {
    let mut updated = current.clone();
    updated.pin_on_top = pinned;
    apply(pinned)?;
    if let Err(error) = store.save_settings(&updated).await {
        if let Err(rollback) = apply(current.pin_on_top) {
            tracing::error!("保存置顶设置失败：{error}，恢复窗口状态失败：{rollback}");
            return Err(rollback.into());
        }
        return Err(error);
    }
    current.pin_on_top = pinned;
    Ok(())
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MainWindowAction {
    Minimize,
    ToggleMaximize,
    Close,
}

#[tauri::command]
pub async fn control_main_window(app: AppHandle, action: MainWindowAction) -> AppResult<()> {
    let window = main_window(&app)?;
    match action {
        MainWindowAction::Minimize => window.minimize()?,
        MainWindowAction::ToggleMaximize if window.is_maximized()? => window.unmaximize()?,
        MainWindowAction::ToggleMaximize => window.maximize()?,
        // Goes through the existing CloseRequested handler, which hides the
        // window to the tray instead of quitting the app.
        MainWindowAction::Close => window.close()?,
    }

    Ok(())
}

fn clamp_main_window_height(height: f64, max_height: Option<f64>) -> Option<f64> {
    if !height.is_finite() || height <= 0.0 {
        return None;
    }
    let max_height = max_height
        .filter(|value| value.is_finite() && *value > 0.0)
        .unwrap_or(MAIN_WINDOW_FALLBACK_MAX_HEIGHT)
        .max(MAIN_WINDOW_MIN_HEIGHT);
    Some(height.clamp(MAIN_WINDOW_MIN_HEIGHT, max_height))
}

/// Geometry of the main window in logical pixels, plus whether the OS owns its
/// size (maximized / fullscreen). The UI uses this to avoid resizing a
/// maximized window and to remember the size to restore when settings close.
#[derive(serde::Serialize)]
pub struct MainWindowMetrics {
    pub custom_titlebar: bool,
    pub width: f64,
    pub height: f64,
    pub maximized: bool,
    pub fullscreen: bool,
}

#[tauri::command]
pub async fn main_window_metrics(app: AppHandle) -> AppResult<MainWindowMetrics> {
    let window = main_window(&app)?;
    let size = window
        .inner_size()?
        .to_logical::<f64>(window.scale_factor()?);
    Ok(MainWindowMetrics {
        custom_titlebar: cfg!(target_os = "windows"),
        width: size.width,
        height: size.height,
        maximized: window.is_maximized()?,
        fullscreen: window.is_fullscreen()?,
    })
}

#[tauri::command]
pub async fn resize_main_window(app: AppHandle, height: f64) -> AppResult<()> {
    if let Some(w) = app.get_webview_window("main") {
        use tauri::LogicalSize;
        // On Windows set_size on a maximized window clears the maximized state,
        // and fullscreen windows belong to the OS as well. Ignore resizes while
        // either is active instead of silently changing the window geometry.
        if w.is_maximized().unwrap_or(false) || w.is_fullscreen().unwrap_or(false) {
            return Ok(());
        }

        let scale = w.scale_factor().unwrap_or(1.0);
        let max_height = w
            .current_monitor()
            .ok()
            .flatten()
            .map(|monitor| monitor.size().height as f64 / scale)
            .filter(|value| value.is_finite() && *value > 0.0);
        let Some(target_height) = clamp_main_window_height(height, max_height) else {
            return Ok(());
        };

        // Preserve the user's current (possibly manually-resized) width and only
        // adjust the height for the settings panel. Fall back to WIN_WIDTH if the
        // current size can't be read.
        let current = w
            .inner_size()
            .ok()
            .filter(|_| scale > 0.0)
            .map(|physical| {
                (
                    physical.width as f64 / scale,
                    physical.height as f64 / scale,
                )
            });
        let width = current
            .map(|(width, _)| width)
            .filter(|width| *width > 0.0)
            .unwrap_or(WIN_WIDTH);

        // No-op when the height already matches (within rounding); this keeps
        // repeated settings interactions from issuing redundant set_size calls.
        if let Some((_, current_height)) = current {
            if (current_height - target_height).abs() < 0.5 {
                return Ok(());
            }
        }

        let _ = w.set_size(LogicalSize::new(width, target_height));
    }
    Ok(())
}

#[tauri::command]
pub async fn hide_window(app: AppHandle) -> AppResult<()> {
    hide_main_window_to_background(&app);
    Ok(())
}

pub fn note_main_window_shown(app: &AppHandle, shown: bool) {
    if let Some(state) = app.try_state::<SharedState>() {
        state.set_main_window_shown(shown);
    }
}

fn instant_hide(window: &tauri::WebviewWindow) {
    #[cfg(target_os = "macos")]
    {
        use objc2_app_kit::{NSWindow, NSWindowAnimationBehavior};
        if let Ok(raw) = window.ns_window() {
            unsafe {
                let ns_window: &NSWindow = &*raw.cast();
                // 2 is NSWindowAnimationBehaviorNone
                ns_window.setAnimationBehavior(NSWindowAnimationBehavior(2));
            }
        }
    }
    let _ = window.hide();
}

fn hide_main_window_before_capture(app: &AppHandle) -> bool {
    if let Some(main_window) = app.get_webview_window("main") {
        let was_visible = app
            .try_state::<SharedState>()
            .map(|state| state.main_window_shown())
            .unwrap_or_else(|| main_window.is_visible().unwrap_or(false));
        if was_visible || main_window.is_visible().unwrap_or(false) {
            instant_hide(&main_window);
            note_main_window_shown(app, false);
        }
        was_visible
    } else {
        false
    }
}

fn toggle_main_window_from_popup_shortcut(app: &AppHandle) -> AppResult<()> {
    let existing = app.get_webview_window(MAIN_WINDOW_LABEL);

    // Prefer the logical flag: global shortcuts steal focus, so OS
    // `is_visible()` / `is_focused()` often look like the window is gone.
    let is_shown = existing.is_some()
        && app
            .try_state::<SharedState>()
            .map(|state| state.main_window_shown())
            .unwrap_or(false);
    let is_minimized = existing
        .as_ref()
        .map(|window| window.is_minimized().unwrap_or(false))
        .unwrap_or(false);
    match decide_popup_shortcut_action(is_shown, is_minimized) {
        PopupShortcutAction::HideWindow => {
            hide_main_window_to_background(app);
        }
        PopupShortcutAction::ShowWindowAndFocusInput => {
            #[cfg(target_os = "macos")]
            app.set_dock_visibility(true)?;
            let created = existing.is_none();
            let window = match existing {
                Some(window) => window,
                None => ensure_main_window(app)?,
            };
            window.unminimize()?;
            window.show()?;
            note_main_window_shown(app, true);
            window.set_focus()?;
            if created {
                // A freshly built webview is not listening yet, so the event
                // would be lost; the frontend consumes this flag after boot.
                if let Some(state) = app.try_state::<SharedState>() {
                    state.set_focus_input_pending(true);
                }
            } else {
                // 显示窗口由后端负责，真正聚焦哪个输入控件交给前端决定，避免后端耦合 DOM 细节。
                app.emit_to(MAIN_WINDOW_LABEL, FOCUS_TEXT_INPUT_EVENT, serde_json::json!({}))?;
            }
        }
    }

    Ok(())
}

/// The main window reports this once its UI is ready to receive focus.
#[tauri::command]
pub fn take_pending_focus_input(state: State<'_, SharedState>) -> bool {
    state.take_focus_input_pending()
}

#[tauri::command]
pub async fn capture_debug_log(message: String) -> AppResult<()> {
    let _ = &message;
    #[cfg(target_os = "macos")]
    capture::debug_log(format!("[timeline][ui] {message}"));
    Ok(())
}

// ── Capture flow ────────────────────────────────────────────────────────────

#[tauri::command]
pub async fn begin_capture(app: AppHandle, state: State<'_, SharedState>) -> AppResult<()> {
    begin_capture_with_mode(app, state, CaptureMode::Translate).await
}

#[tauri::command]
pub async fn begin_copy_capture(app: AppHandle, state: State<'_, SharedState>) -> AppResult<()> {
    begin_capture_with_mode(app, state, CaptureMode::CopyText).await
}

async fn toggle_capture(
    app: AppHandle,
    state: State<'_, SharedState>,
    mode: CaptureMode,
) -> AppResult<()> {
    let in_progress = *state.capture_in_progress.read().await;
    match decide_capture_hotkey_action(in_progress) {
        CaptureHotkeyAction::Cancel => cancel_capture(app, state).await,
        CaptureHotkeyAction::Start => begin_capture_with_mode(app, state, mode).await,
    }
}

async fn begin_capture_with_mode(
    app: AppHandle,
    state: State<'_, SharedState>,
    mode: CaptureMode,
) -> AppResult<()> {
    let mut capture_in_progress = state.capture_in_progress.write().await;
    if *capture_in_progress {
        return Err(AppError::Capture(
            "a capture session is already running".into(),
        ));
    }
    *capture_in_progress = true;
    drop(capture_in_progress);

    *state.capture_mode.write().await = mode;

    let result = begin_capture_impl(&app, state.inner()).await;
    if let Err(err) = &result {
        tracing::error!("capture failed: {err}");
        reset_capture_state(state.inner()).await;
        let message = format!("截图失败：{err}");
        emit_workflow_state(&app, &message, "error", false).ok();
    }
    result
}

async fn begin_capture_impl(app: &AppHandle, state: &SharedState) -> AppResult<()> {
    if let Some(w) = app.get_webview_window(OVERLAY_WINDOW_LABEL) {
        let _ = w.close();
    }

    #[cfg(target_os = "macos")]
    {
        let dir = capture::debug_reset_dir()?;
        capture::debug_log(format!("[begin] debug dir={}", dir.display()));
        // Check before hiding the main window. Without permission macOS returns
        // a valid-looking black frame, which previously became a fullscreen
        // black overlay and looked like the external display had powered off.
        capture::ensure_screen_capture_permission()?;
    }

    let t0 = std::time::Instant::now();
    #[cfg(target_os = "macos")]
    capture_timeline(&t0, "begin_capture_impl entered");

    let restore_main_window = hide_main_window_before_capture(app);

    #[cfg(target_os = "macos")]
    capture_timeline(&t0, "main window hidden");

    #[cfg(target_os = "macos")]
    {
        let monitor = tokio::task::spawn_blocking(capture::find_cursor_monitor)
            .await
            .map_err(|e| AppError::Capture(format!("find monitor task failed: {e}")))??;

        tracing::info!(
            "[PERF] find_cursor_monitor: {:?} (scale={})",
            t0.elapsed(),
            monitor.scale_factor
        );
        capture::debug_log(format!(
            "[begin] cursor monitor x={} y={} width={} height={} scale_factor={} display_id={}",
            monitor.x, monitor.y, monitor.width, monitor.height, monitor.scale_factor, monitor.display_id
        ));
        capture_timeline(&t0, "cursor monitor resolved");

        let scale_factor = monitor.scale_factor;
        let display_id = monitor.display_id;

        let captured = tokio::task::spawn_blocking(move || capture::capture_screen_with_preview(display_id))
            .await
            .map_err(|e| AppError::Capture(format!("capture task failed: {e}")))??;
        let rgba: Arc<[u8]> = captured.rgba_bytes.into();
        let w = captured.width;
        let h = captured.height;

        tracing::info!(
            "[PERF] capture_to_memory: {:?} | {}x{} ({:.1} MB RGBA)",
            t0.elapsed(),
            w,
            h,
            rgba.len() as f64 / 1_048_576.0
        );
        capture::debug_log(format!(
            "[begin] capture_to_memory -> {}x{} rgba_bytes={} scale_factor={}",
            w,
            h,
            rgba.len(),
            scale_factor
        ));
        capture_timeline(&t0, format!("screen capture ready {}x{}", w, h));

        let preview_started = std::time::Instant::now();
        let (preview_image_base64, preview_image_mime) =
            build_capture_preview_base64(captured.preview_bytes, captured.preview_mime);
        capture::debug_log(format!(
            "[preview] ready after {:?}",
            preview_started.elapsed()
        ));
        capture_timeline(
            &t0,
            format!(
                "preview payload ready mime={} base64_chars={}",
                preview_image_mime,
                preview_image_base64.len()
            ),
        );

        // Tauri's physical window APIs expect device pixels. The monitor geometry
        // reported above is in macOS points, so convert before sizing the capture
        // window or it appears as a smaller corner window on Retina displays.
        let window_x = ((monitor.x as f64) * scale_factor).round() as i32;
        let window_y = ((monitor.y as f64) * scale_factor).round() as i32;
        let window_width = w;
        let window_height = h;

        capture::debug_log(format!(
            "[begin] opening capture window physical x={} y={} width={} height={} logical={}x{}",
            window_x, window_y, window_width, window_height, monitor.width, monitor.height
        ));

        *state.capture_session.write().await = Some(crate::app_state::ActiveCaptureSession {
            rgba,
            img_w: w,
            img_h: h,
            scale_factor,
            monitor_x: monitor.x,
            monitor_y: monitor.y,
            monitor_width: monitor.width,
            monitor_height: monitor.height,
            display_id,
            preview_image_base64: Some(preview_image_base64),
            preview_image_mime,
            restore_main_window,
        });
        capture_timeline(&t0, "capture session stored");

        create_capture_window(app, window_x, window_y, window_width, window_height)?;
        capture_timeline(&t0, "capture window created");
        emit_workflow_state(app, capture_prompt_message(state).await, "", false)?;
    }

    #[cfg(target_os = "windows")]
    {
        // B1: Windows single-screen fallback (Issue #26).
        // Only capture the monitor under the cursor and cover it with a
        // borderless fullscreen window (monitor_count = 1). This matches the
        // mature per-display approach (PowerToys OCR, ShareX, Flameshot) and
        // avoids the cross-monitor virtual-desktop window introduced in
        // 83aecd7, which paints black when Windows re-scales it under
        // per-monitor DPI. Trade-off: cross-monitor drag from #16 is
        // temporarily unavailable on Windows; capture each display by
        // invoking capture on that display. Linux keeps virtual desktop.
        let result = tokio::task::spawn_blocking(capture::find_cursor_monitor)
            .await
            .map_err(|e| AppError::Capture(format!("find monitor task failed: {e}")))??;

        let monitor = result.monitor;
        tracing::info!(
            "[PERF] find_cursor_monitor: {:?} (scale={})",
            t0.elapsed(),
            monitor.scale_factor
        );

        let scale_factor = monitor.scale_factor;
        let screen = result.screen;
        let (rgba, w, h) =
            tokio::task::spawn_blocking(move || capture::capture_screen_to_memory(screen))
                .await
                .map_err(|e| AppError::Capture(format!("capture task failed: {e}")))??;
        // Freeze the snapshot once and share it by refcount: the session, the
        // capture-window command and the event loop all need it (previously
        // each held a full Vec clone).
        let rgba: Arc<[u8]> = rgba.into();

        tracing::info!(
            "[PERF] capture_cursor_monitor: {:?} | {}x{} ({:.1} MB RGBA)",
            t0.elapsed(),
            w,
            h,
            rgba.len() as f64 / 1_048_576.0
        );

        *state.capture_session.write().await = Some(crate::app_state::ActiveCaptureSession {
            rgba: rgba.clone(),
            img_w: w,
            img_h: h,
            scale_factor,
            monitor_x: monitor.x,
            monitor_y: monitor.y,
            monitor_width: monitor.width,
            monitor_height: monitor.height,
            preview_image_base64: None,
            preview_image_mime: String::new(),
            restore_main_window,
        });

        let (event_tx, event_rx) = mpsc::channel::<CaptureEvent>();
        capture_window::start_capture(
            rgba.clone(), w, h, scale_factor, monitor.x, monitor.y, 1, event_tx,
        )
        .map_err(AppError::Capture)?;
        tracing::info!("[PERF] start_capture_native: {:?}", t0.elapsed());

        let state_clone = state.clone();
        let app_clone = app.clone();
        tokio::spawn(async move {
            handle_capture_events(event_rx, rgba, w, scale_factor, state_clone, app_clone).await;
        });
    }

    #[cfg(target_os = "linux")]
    {
        let result = tokio::task::spawn_blocking(capture::find_cursor_monitor)
            .await
            .map_err(|e| AppError::Capture(format!("find monitor task failed: {e}")))??;

        let monitor = result.monitor;
        tracing::info!(
            "[PERF] find_cursor_monitor: {:?} (scale={})",
            t0.elapsed(),
            monitor.scale_factor
        );

        let scale_factor = monitor.scale_factor;
        // Capture every display into one virtual desktop so one selection can
        // cross monitor boundaries without restarting the screenshot flow.
        let desktop = tokio::task::spawn_blocking(capture::capture_virtual_desktop_to_memory)
            .await
            .map_err(|e| AppError::Capture(format!("capture task failed: {e}")))??;
        let rgba: Arc<[u8]> = desktop.rgba.into();
        let w = desktop.width;
        let h = desktop.height;

        tracing::info!(
            "[PERF] capture_virtual_desktop: {:?} | {} displays, {}x{} ({:.1} MB RGBA)",
            t0.elapsed(),
            desktop.monitor_count,
            w,
            h,
            rgba.len() as f64 / 1_048_576.0
        );

        *state.capture_session.write().await = Some(crate::app_state::ActiveCaptureSession {
            rgba: rgba.clone(),
            img_w: w,
            img_h: h,
            scale_factor,
            monitor_x: desktop.x,
            monitor_y: desktop.y,
            monitor_width: desktop.width,
            monitor_height: desktop.height,
            preview_image_base64: None,
            preview_image_mime: String::new(),
            restore_main_window,
        });

        let (event_tx, event_rx) = mpsc::channel::<CaptureEvent>();
        capture_window::start_capture(
            rgba.clone(), w, h, scale_factor, desktop.x, desktop.y, desktop.monitor_count, event_tx,
        )
        .map_err(AppError::Capture)?;
        tracing::info!("[PERF] start_capture_native: {:?}", t0.elapsed());

        let state_clone = state.clone();
        let app_clone = app.clone();
        tokio::spawn(async move {
            handle_capture_events(event_rx, rgba, w, scale_factor, state_clone, app_clone).await;
        });
    }

    #[cfg(not(target_os = "macos"))]
    emit_workflow_state(app, capture_prompt_message(state).await, "", false)?;
    Ok(())
}

async fn capture_prompt_message(state: &SharedState) -> &'static str {
    match *state.capture_mode.read().await {
        CaptureMode::CopyText => "请框选需要复制的文字",
        CaptureMode::Translate => "请框选需要翻译的区域",
    }
}

#[tauri::command]
pub async fn load_capture_payload(state: State<'_, SharedState>) -> AppResult<CaptureViewPayload> {
    let guard = state.capture_session.read().await;
    let session = guard
        .as_ref()
        .ok_or_else(|| AppError::Capture("capture payload missing".into()))?;

    let image_base64 = session
        .preview_image_base64
        .clone()
        .ok_or_else(|| AppError::Capture("capture preview not ready".into()))?;

    #[cfg(target_os = "macos")]
    capture::debug_log(format!(
        "[timeline][backend] load_capture_payload ready mime={} size={}x{} base64_chars={}",
        session.preview_image_mime,
        session.img_w,
        session.img_h,
        image_base64.len()
    ));

    Ok(CaptureViewPayload {
        image_base64,
        image_mime: session.preview_image_mime.clone(),
        image_width: session.img_w,
        image_height: session.img_h,
        copy_text_mode: *state.capture_mode.read().await == CaptureMode::CopyText,
    })
}

#[tauri::command]
pub async fn submit_capture_selection(
    app: AppHandle,
    state: State<'_, SharedState>,
    selection: CaptureRect,
) -> AppResult<CaptureTranslatePayload> {
    if selection.width <= 4 || selection.height <= 4 {
        return Err(AppError::Capture("selection too small".into()));
    }

    let mode = *state.capture_mode.read().await;
    if mode == CaptureMode::CopyText {
        emit_workflow_state(&app, "正在识别文字…", "", true).ok();

        let result = async {
            let (crop, scale_factor) = {
                let guard = state.capture_session.read().await;
                let session = guard
                    .as_ref()
                    .ok_or_else(|| AppError::Capture("capture session missing".into()))?;
                (
                    capture_window::crop_rgba(
                        &session.rgba,
                        session.img_w,
                        selection.x,
                        selection.y,
                        selection.width,
                        selection.height,
                    ),
                    session.scale_factor,
                )
            };

            let png_bytes = encode_cropped_png(crop, selection.width, selection.height).await?;
            let ocr_result = ocr_extract_text(state.inner(), png_bytes, &selection, scale_factor).await?;
            Ok(ocr_result)
        }.await;

        match result {
            Ok(ocr_result) => {
                // Copy to clipboard
                if let Err(e) = copy_to_clipboard(&ocr_result.text) {
                    tracing::warn!("clipboard copy failed: {e}");
                }
                let _ = close_capture_window(&app);
                reset_capture_state(state.inner()).await;
                emit_workflow_state(&app, "", "", false).ok();
                Ok(CaptureTranslatePayload {
                    image_base64: String::new(),
                    selection,
                })
            }
            Err(err) => {
                 #[cfg(target_os = "macos")]
                 capture::debug_log(format!("[select] ocr error={err}"));
                 emit_workflow_state(&app, "识别失败", "error", false).ok();
                 Err(err)
             }
        }
    } else {
        emit_workflow_state(&app, "正在翻译…", "", true).ok();

        let result = async {
            let (crop, scale_factor) = {
                let guard = state.capture_session.read().await;
                let session = guard
                    .as_ref()
                    .ok_or_else(|| AppError::Capture("capture session missing".into()))?;

                #[cfg(target_os = "macos")]
                capture::debug_log(format!(
                    "[select] x={} y={} width={} height={} source_image={}x{} scale_factor={}",
                    selection.x,
                    selection.y,
                    selection.width,
                    selection.height,
                    session.img_w,
                    session.img_h,
                    session.scale_factor
                ));

                (
                    capture_window::crop_rgba(
                        &session.rgba,
                        session.img_w,
                        selection.x,
                        selection.y,
                        selection.width,
                        selection.height,
                    ),
                    session.scale_factor,
                )
            };

            let png_bytes = encode_cropped_png(crop, selection.width, selection.height).await?;
            #[cfg(target_os = "macos")]
            capture::debug_write_bytes("03_crop.png", &png_bytes);
            let image_base64 =
                translate_capture_png(state.inner(), png_bytes, &selection, scale_factor).await?;

            Ok::<CaptureTranslatePayload, AppError>(CaptureTranslatePayload {
                image_base64,
                selection,
            })
        }
        .await;

        match result {
            Ok(payload) => {
                emit_workflow_state(&app, "翻译完成", "ok", false).ok();
                Ok(payload)
            }
            Err(err) => {
                #[cfg(target_os = "macos")]
                capture::debug_log(format!("[select] error={err}"));
                emit_workflow_state(&app, "翻译失败", "error", false).ok();
                Err(err)
            }
        }
    }
}

async fn handle_capture_events(
    event_rx: mpsc::Receiver<CaptureEvent>,
    rgba: Arc<[u8]>,
    img_w: u32,
    scale_factor: f64,
    state: SharedState,
    app: AppHandle,
) {
    let rx = std::sync::Arc::new(std::sync::Mutex::new(event_rx));

    loop {
        let rx_clone = rx.clone();
        let event = tokio::task::spawn_blocking(move || rx_clone.lock().unwrap().recv()).await;

        let event = match event {
            Ok(Ok(e)) => e,
            _ => break,
        };

        match event {
            CaptureEvent::Selection { x, y, w, h } => {
                let mode = *state.capture_mode.read().await;

                if mode == CaptureMode::CopyText {
                    emit_workflow_state(&app, "正在识别文字…", "", true).ok();
                    let _ = capture_window::capture_proxy().send_event(CaptureCommand::ShowLoading);

                    let crop = capture_window::crop_rgba(&rgba, img_w, x, y, w, h);
                    let rect = CaptureRect { x, y, width: w, height: h };

                    let png_bytes = match encode_cropped_png(crop, w, h).await {
                        Ok(bytes) => bytes,
                        Err(e) => {
                            tracing::error!("PNG encode failed: {e}");
                            emit_workflow_state(&app, "截图编码失败", "error", false).ok();
                            continue;
                        }
                    };

                    match ocr_extract_text(&state, png_bytes, &rect, scale_factor).await {
                        Ok(ocr_result) => {
                            if let Err(e) = copy_to_clipboard(&ocr_result.text) {
                                tracing::warn!("clipboard copy failed: {e}");
                            }
                            let _ = capture_window::capture_proxy().send_event(CaptureCommand::Close);
                            emit_workflow_state(&app, "", "", false).ok();
                        }
                        Err(e) => {
                            tracing::error!("OCR error: {e}");
                            emit_workflow_state(&app, "识别失败", "error", false).ok();
                            let _ = capture_window::capture_proxy().send_event(CaptureCommand::Close);
                            break;
                        }
                    }
                } else {
                    emit_workflow_state(&app, "正在翻译…", "", true).ok();
                    let _ = capture_window::capture_proxy().send_event(CaptureCommand::ShowLoading);

                    let crop = capture_window::crop_rgba(&rgba, img_w, x, y, w, h);
                    let rect = CaptureRect {
                        x,
                        y,
                        width: w,
                        height: h,
                    };

                    let png_bytes = match encode_cropped_png(crop, w, h).await {
                        Ok(bytes) => bytes,
                        Err(e) => {
                            tracing::error!("PNG encode failed: {e}");
                            emit_workflow_state(&app, "截图编码失败", "error", false).ok();
                            continue;
                        }
                    };

                    match translate_capture_png(&state, png_bytes, &rect, scale_factor).await {
                        Ok(image_base64) => {
                            if !image_base64.is_empty() {
                                match BASE64_STANDARD.decode(&image_base64) {
                                    Ok(jpeg_bytes) => {
                                        let rgba_result = tokio::task::spawn_blocking(move || {
                                            decode_jpeg_to_rgba(&jpeg_bytes)
                                        })
                                        .await;

                                        match rgba_result {
                                            Ok(Ok((result_rgba, rw, rh))) => {
                                                let _ = capture_window::capture_proxy().send_event(
                                                    CaptureCommand::ShowResult {
                                                        rgba_bytes: result_rgba,
                                                        x,
                                                        y,
                                                        w: rw,
                                                        h: rh,
                                                    },
                                                );
                                            }
                                            Ok(Err(e)) => tracing::warn!("JPEG decode: {e}"),
                                            Err(e) => tracing::warn!("spawn_blocking JPEG: {e}"),
                                        }
                                    }
                                    Err(e) => tracing::warn!("base64 decode: {e}"),
                                }
                            }

                            emit_workflow_state(&app, "翻译完成", "ok", false).ok();
                        }
                        Err(e) => {
                            tracing::error!("Translation error: {e}");
                            emit_workflow_state(&app, "翻译失败", "error", false).ok();
                            let _ = capture_window::capture_proxy().send_event(CaptureCommand::Close);
                            break;
                        }
                    }
                }
            }
            CaptureEvent::Cancelled => break,
        }
    }

    restore_main_window_if_needed(&app, &state).await;
    reset_capture_state(&state).await;
    emit_workflow_state(&app, "", "", false).ok();
}

#[tauri::command]
pub async fn cancel_capture(app: AppHandle, state: State<'_, SharedState>) -> AppResult<()> {
    restore_main_window_if_needed(&app, state.inner()).await;
    #[cfg(target_os = "macos")]
    capture::debug_log("[cancel] capture cancelled");

    reset_capture_state(state.inner()).await;

    let _ = close_capture_window(&app);
    #[cfg(not(target_os = "macos"))]
    let _ = capture_window::capture_proxy().send_event(CaptureCommand::Close);

    emit_workflow_state(&app, "", "", false)?;
    Ok(())
}

fn close_capture_window(app: &AppHandle) -> AppResult<()> {
    if let Some(w) = app.get_webview_window(CAPTURE_WINDOW_LABEL) {
        w.hide()?;
    }
    Ok(())
}

// ── Overlay (kept for standalone use) ───────────────────────────────────────

#[tauri::command]
pub async fn show_overlay(
    app: AppHandle,
    state: State<'_, SharedState>,
    payload: OverlayPayload,
) -> AppResult<()> {
    *state.overlay_payload.write().await = Some(payload.clone());
    create_overlay_window(
        &app,
        payload.selection.monitor_x,
        payload.selection.monitor_y,
        payload.selection.monitor_width,
        payload.selection.monitor_height,
    )?;
    Ok(())
}

#[tauri::command]
pub async fn load_overlay_payload(state: State<'_, SharedState>) -> AppResult<OverlayPayload> {
    state
        .overlay_payload
        .read()
        .await
        .clone()
        .ok_or_else(|| tauri::Error::AssetNotFound("overlay payload missing".into()).into())
}

#[tauri::command]
pub async fn close_overlay(app: AppHandle, state: State<'_, SharedState>) -> AppResult<()> {
    *state.overlay_payload.write().await = None;
    if let Some(w) = app.get_webview_window(OVERLAY_WINDOW_LABEL) {
        w.close()?;
    }
    Ok(())
}

// ── Helpers ─────────────────────────────────────────────────────────────────

async fn reset_capture_state(state: &SharedState) {
    #[cfg(target_os = "macos")]
    capture::debug_log("[state] reset capture state");
    *state.capture_in_progress.write().await = false;
    *state.capture_session.write().await = None;
    *state.capture_mode.write().await = CaptureMode::default();
}

async fn restore_main_window_if_needed(app: &AppHandle, state: &SharedState) {
    let should_restore = state
        .capture_session
        .read()
        .await
        .as_ref()
        .map(|session| session.restore_main_window)
        .unwrap_or(false);

    if should_restore {
        #[cfg(target_os = "macos")]
        let _ = app.set_dock_visibility(true);

        if let Some(main_window) = app.get_webview_window("main") {
            let _ = main_window.show();
            let _ = main_window.set_focus();
            note_main_window_shown(app, true);
        }
    }
}

#[cfg(target_os = "macos")]
fn build_capture_preview_base64(preview_bytes: Vec<u8>, preview_mime: &str) -> (String, String) {
    let extension = preview_mime
        .split('/')
        .nth(1)
        .filter(|value| !value.is_empty())
        .unwrap_or("bin");
    capture::debug_write_bytes(&format!("02_preview.{extension}"), &preview_bytes);
    capture::debug_log(format!(
        "[preview] reused capture preview mime={} bytes={}",
        preview_mime,
        preview_bytes.len()
    ));
    (BASE64_STANDARD.encode(preview_bytes), preview_mime.to_string())
}

#[cfg(target_os = "macos")]
fn capture_timeline(started: &std::time::Instant, message: impl AsRef<str>) {
    capture::debug_log(format!(
        "[timeline][backend] +{}ms {}",
        started.elapsed().as_millis(),
        message.as_ref()
    ));
}

async fn encode_cropped_png(crop: Vec<u8>, w: u32, h: u32) -> AppResult<Vec<u8>> {
    tokio::task::spawn_blocking(move || capture_window::encode_png(&crop, w, h))
        .await
        .map_err(|e| AppError::Capture(format!("PNG encode task failed: {e}")))?
}

async fn translate_capture_png(
    state: &SharedState,
    png_bytes: Vec<u8>,
    rect: &CaptureRect,
    scale_factor: f64,
) -> AppResult<String> {
    let (settings, monitor_x, monitor_y, monitor_width, monitor_height) = {
        let guard = state.capture_session.read().await;
        let session = guard
            .as_ref()
            .ok_or_else(|| AppError::Capture("capture session missing".into()))?;
        (
            state.settings.read().await.clone(),
            session.monitor_x,
            session.monitor_y,
            session.monitor_width,
            session.monitor_height,
        )
    };
    let response = state
        .api_client
        .translate_image_bytes(
            png_bytes,
            "capture.png".into(),
            "image/png".into(),
            settings.from_lang.clone(),
            settings.to_lang.clone(),
            SelectionPayload {
                x: 0.0,
                y: 0.0,
                width: rect.width as f64,
                height: rect.height as f64,
                monitor_id: format!(
                    "capture:{}:{}:{}:{}",
                    rect.x, rect.y, rect.width, rect.height
                ),
                monitor_x,
                monitor_y,
                monitor_width,
                monitor_height,
                monitor_scale_factor: scale_factor,
            },
            None,
            &settings,
        )
        .await?;

    tracing::info!(
        "API response: request_id={}, rendered_image len={}, regions={}",
        response.request_id,
        response.rendered_image_base64.len(),
        response.regions.len()
    );
    #[cfg(target_os = "macos")]
    capture::debug_log(format!(
        "[translate] request_id={} rendered_b64_len={} regions={}",
        response.request_id,
        response.rendered_image_base64.len(),
        response.regions.len()
    ));

    if let Ok(mut history) = state.config_store.load_history().await {
        history.push(response.history_item.clone());
        let _ = state.config_store.save_history(&history).await;
    }

    #[cfg(target_os = "macos")]
    if !response.rendered_image_base64.is_empty() {
        if let Ok(bytes) = BASE64_STANDARD.decode(&response.rendered_image_base64) {
            capture::debug_write_bytes("04_translated.jpg", &bytes);
        }
    }

    Ok(response.rendered_image_base64)
}

async fn ocr_extract_text(
    state: &SharedState,
    png_bytes: Vec<u8>,
    rect: &CaptureRect,
    scale_factor: f64,
) -> AppResult<OcrTextResult> {
    let (settings, monitor_x, monitor_y, monitor_width, monitor_height) = {
        let guard = state.capture_session.read().await;
        let session = guard
            .as_ref()
            .ok_or_else(|| AppError::Capture("capture session missing".into()))?;
        (
            state.settings.read().await.clone(),
            session.monitor_x,
            session.monitor_y,
            session.monitor_width,
            session.monitor_height,
        )
    };
    let response = state
        .api_client
        .translate_image_bytes(
            png_bytes,
            "capture.png".into(),
            "image/png".into(),
            settings.from_lang.clone(),
            settings.to_lang.clone(),
            SelectionPayload {
                x: 0.0,
                y: 0.0,
                width: rect.width as f64,
                height: rect.height as f64,
                monitor_id: format!(
                    "capture:{}:{}:{}:{}",
                    rect.x, rect.y, rect.width, rect.height
                ),
                monitor_x,
                monitor_y,
                monitor_width,
                monitor_height,
                monitor_scale_factor: scale_factor,
            },
            None,
            &settings,
        )
        .await?;

    let text = response
        .regions
        .iter()
        .map(|r| r.source.as_str())
        .collect::<Vec<_>>()
        .join("\n");

    Ok(OcrTextResult {
        text,
        request_id: response.request_id,
        lan_from: response.lan_from,
    })
}

fn copy_to_clipboard(text: &str) -> AppResult<()> {
    let mut clipboard = arboard::Clipboard::new()
        .map_err(|e| AppError::Capture(format!("clipboard init failed: {e}")))?;
    clipboard
        .set_text(text.to_owned())
        .map_err(|e| AppError::Capture(format!("clipboard set_text failed: {e}")))?;
    Ok(())
}

fn emit_workflow_state(app: &AppHandle, message: &str, kind: &str, busy: bool) -> AppResult<()> {
    // Captures also run from the tray while the main window is closed and
    // destroyed; there is no listener to update then.
    if app.get_webview_window(MAIN_WINDOW_LABEL).is_some() {
        app.emit_to(
            MAIN_WINDOW_LABEL,
            "workflow:state",
            serde_json::json!({
                "message": message,
                "type": kind,
                "busy": busy,
            }),
        )?;
    }
    Ok(())
}

fn decode_jpeg_to_rgba(jpeg_bytes: &[u8]) -> AppResult<(Vec<u8>, u32, u32)> {
    use image::ImageReader;
    let img = ImageReader::new(std::io::Cursor::new(jpeg_bytes))
        .with_guessed_format()
        .map_err(|e| AppError::Capture(format!("image reader: {e}")))?
        .decode()
        .map_err(|e| AppError::Capture(format!("image decode: {e}")))?
        .into_rgba8();
    let w = img.width();
    let h = img.height();
    Ok((img.into_raw(), w, h))
}

#[cfg(target_os = "macos")]
fn create_capture_window(
    app: &AppHandle,
    x: i32,
    y: i32,
    width: u32,
    height: u32,
) -> AppResult<()> {
    #[cfg(target_os = "macos")]
    let t0 = std::time::Instant::now();

    if let Some(w) = app.get_webview_window(CAPTURE_WINDOW_LABEL) {
        w.set_position(Position::Physical(PhysicalPosition::new(x, y)))?;
        w.set_size(Size::Physical(PhysicalSize::new(width, height)))?;
        let _ = w.set_visible_on_all_workspaces(true);
        let _ = w.eval("window.location.reload()");
        w.show()?;
        configure_capture_window_macos(&w)?;
        w.set_focus()?;
        capture::debug_log(format!(
            "[timeline][backend][window] +{}ms reused existing capture window",
            t0.elapsed().as_millis()
        ));
        return Ok(());
    }

    let url = WebviewUrl::App("capture.html".into());
    let window = WebviewWindowBuilder::new(app, CAPTURE_WINDOW_LABEL, url)
        .title("Capture")
        .decorations(false)
        .always_on_top(true)
        .skip_taskbar(true)
        .shadow(false)
        .resizable(false)
        .focused(true)
        .visible(false)
        .position(0.0, 0.0)
        .inner_size(100.0, 100.0)
        .build()?;
    #[cfg(target_os = "macos")]
    capture::debug_log(format!(
        "[timeline][backend][window] +{}ms builder finished",
        t0.elapsed().as_millis()
    ));
    window.set_position(Position::Physical(PhysicalPosition::new(x, y)))?;
    #[cfg(target_os = "macos")]
    capture::debug_log(format!(
        "[timeline][backend][window] +{}ms position set x={} y={}",
        t0.elapsed().as_millis(),
        x,
        y
    ));
    window.set_size(Size::Physical(PhysicalSize::new(width, height)))?;
    #[cfg(target_os = "macos")]
    capture::debug_log(format!(
        "[timeline][backend][window] +{}ms size set {}x{}",
        t0.elapsed().as_millis(),
        width,
        height
    ));
    #[cfg(target_os = "macos")]
    let _ = window.set_visible_on_all_workspaces(true);
    #[cfg(target_os = "macos")]
    capture::debug_log(format!(
        "[timeline][backend][window] +{}ms visible_on_all_workspaces set",
        t0.elapsed().as_millis()
    ));
    window.show()?;
    #[cfg(target_os = "macos")]
    capture::debug_log(format!(
        "[timeline][backend][window] +{}ms window shown",
        t0.elapsed().as_millis()
    ));
    #[cfg(target_os = "macos")]
    configure_capture_window_macos(&window)?;
    window.set_focus()?;
    #[cfg(target_os = "macos")]
    capture::debug_log(format!(
        "[timeline][backend][window] +{}ms window focused",
        t0.elapsed().as_millis()
    ));
    Ok(())
}

#[cfg(target_os = "macos")]
fn configure_capture_window_macos(window: &tauri::WebviewWindow) -> AppResult<()> {
    use objc2_app_kit::{NSMainMenuWindowLevel, NSWindow, NSWindowCollectionBehavior};

    let (tx, rx) = mpsc::sync_channel(1);
    let dispatcher = window.clone();
    let window = window.clone();
    let t0 = std::time::Instant::now();

    dispatcher.run_on_main_thread(move || {
        let result = (|| -> Result<(), String> {
            let raw = window.ns_window().map_err(|e| e.to_string())?;
            unsafe {
                let ns_window: &NSWindow = &*raw.cast();
                let mut behavior = ns_window.collectionBehavior();
                behavior |= NSWindowCollectionBehavior::CanJoinAllSpaces
                    | NSWindowCollectionBehavior::Stationary
                    | NSWindowCollectionBehavior::FullScreenAuxiliary;
                ns_window.setCollectionBehavior(behavior);
                ns_window.setLevel(NSMainMenuWindowLevel + 1);
                ns_window.setCanHide(false);
                ns_window.setHidesOnDeactivate(false);
                ns_window.orderFrontRegardless();
            }
            Ok(())
        })();

        let _ = tx.send(result);
    })?;

    match rx.recv_timeout(Duration::from_secs(2)) {
        Ok(Ok(())) => {
            capture::debug_log(format!(
                "[begin] promoted capture window above menu bar in {}ms",
                t0.elapsed().as_millis()
            ));
            Ok(())
        }
        Ok(Err(err)) => Err(AppError::Capture(format!(
            "failed to configure macOS capture window: {err}"
        ))),
        Err(err) => Err(AppError::Capture(format!(
            "timed out configuring macOS capture window: {err}"
        ))),
    }
}

fn create_overlay_window(
    app: &AppHandle,
    x: i32,
    y: i32,
    width: u32,
    height: u32,
) -> AppResult<()> {
    if let Some(w) = app.get_webview_window(OVERLAY_WINDOW_LABEL) {
        w.set_position(Position::Physical(PhysicalPosition::new(x, y)))?;
        w.set_size(Size::Physical(PhysicalSize::new(width, height)))?;
        w.show()?;
        w.set_focus()?;
        return Ok(());
    }

    let url = WebviewUrl::App("overlay.html".into());
    let builder = WebviewWindowBuilder::new(app, OVERLAY_WINDOW_LABEL, url)
        .title("Translation Overlay")
        .decorations(false)
        .transparent(true)
        .always_on_top(true)
        .skip_taskbar(true)
        .resizable(false)
        .focused(true)
        .visible(false)
        .position(0.0, 0.0)
        .inner_size(100.0, 100.0);
    let window = with_webview_browser_args(builder).build()?;
    window.set_position(Position::Physical(PhysicalPosition::new(x, y)))?;
    window.set_size(Size::Physical(PhysicalSize::new(width, height)))?;
    window.show()?;
    window.set_focus()?;
    Ok(())
}

#[cfg(test)]
mod window_height_tests {
    use super::{clamp_main_window_height, MAIN_WINDOW_MIN_HEIGHT};

    #[test]
    fn rejects_non_finite_and_non_positive_heights() {
        assert_eq!(clamp_main_window_height(f64::NAN, None), None);
        assert_eq!(clamp_main_window_height(f64::INFINITY, None), None);
        assert_eq!(clamp_main_window_height(0.0, None), None);
        assert_eq!(clamp_main_window_height(-5.0, None), None);
    }

    #[test]
    fn clamps_to_window_minimum_and_monitor_height() {
        assert_eq!(
            clamp_main_window_height(10.0, Some(1080.0)),
            Some(MAIN_WINDOW_MIN_HEIGHT)
        );
        assert_eq!(clamp_main_window_height(1200.0, Some(1080.0)), Some(1080.0));
        assert_eq!(clamp_main_window_height(547.0, Some(1080.0)), Some(547.0));
        assert_eq!(clamp_main_window_height(547.0, None), Some(547.0));
        // A nonsensical monitor bound must still produce a valid range.
        assert_eq!(
            clamp_main_window_height(547.0, Some(10.0)),
            Some(MAIN_WINDOW_MIN_HEIGHT)
        );
    }

    #[test]
    fn custom_titlebar_leaves_room_for_the_app_content() {
        // 88px of app content + the 32px Windows titlebar.
        let expected = if cfg!(target_os = "windows") { 120.0 } else { 88.0 };
        assert_eq!(MAIN_WINDOW_MIN_HEIGHT, expected);
    }
}

#[cfg(all(test, target_os = "windows"))]
mod webview_browser_args_tests {
    use super::WEBVIEW2_ADDITIONAL_BROWSER_ARGS;

    #[test]
    fn disables_gpu_and_keeps_wry_defaults() {
        assert!(WEBVIEW2_ADDITIONAL_BROWSER_ARGS.contains("--disable-gpu"));
        assert!(WEBVIEW2_ADDITIONAL_BROWSER_ARGS.contains(
            "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection"
        ));
    }
}

#[cfg(test)]
mod main_window_action_tests {
    use super::{update_pin, ConfigStore, MainWindowAction};
    use std::cell::Cell;

    #[tokio::test]
    async fn pin_changes_persist_only_when_both_operations_succeed() {
        let directory = std::env::temp_dir().join(format!("glance-pin-{}", uuid::Uuid::new_v4()));
        let store = ConfigStore::new(directory.clone());
        let mut settings = store.load_settings().await.unwrap();
        let pinned = Cell::new(false);
        let apply = |enabled| {
            pinned.set(enabled);
            Ok(())
        };

        update_pin(&mut settings, &store, true, apply).await.unwrap();
        assert!(pinned.get() && settings.pin_on_top);
        assert!(store.load_settings().await.unwrap().pin_on_top);

        let failed = update_pin(&mut settings, &store, false, |_| {
            Err(tauri::Error::WindowNotFound)
        })
        .await;
        assert!(failed.is_err());
        assert!(settings.pin_on_top && store.load_settings().await.unwrap().pin_on_top);

        let blocked = directory.join("settings.json.tmp");
        std::fs::create_dir(&blocked).unwrap();
        assert!(update_pin(&mut settings, &store, false, apply).await.is_err());
        assert!(pinned.get() && settings.pin_on_top);
        assert!(store.load_settings().await.unwrap().pin_on_top);

        std::fs::remove_dir(blocked).unwrap();
        update_pin(&mut settings, &store, false, apply).await.unwrap();
        assert!(!pinned.get() && !settings.pin_on_top);
        assert!(!store.load_settings().await.unwrap().pin_on_top);
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn deserializes_the_three_titlebar_actions() {
        let minimize: MainWindowAction = serde_json::from_str("\"minimize\"").unwrap();
        let maximize: MainWindowAction = serde_json::from_str("\"toggle_maximize\"").unwrap();
        let close: MainWindowAction = serde_json::from_str("\"close\"").unwrap();
        assert!(matches!(minimize, MainWindowAction::Minimize));
        assert!(matches!(maximize, MainWindowAction::ToggleMaximize));
        assert!(matches!(close, MainWindowAction::Close));
    }
}

#[cfg(test)]
mod update_tag_tests {
    use super::normalize_release_tag;

    #[test]
    fn accepts_ordinary_tag_shapes() {
        assert_eq!(normalize_release_tag("v0.2.30").as_deref(), Some("0.2.30"));
        assert_eq!(normalize_release_tag("0.2.30").as_deref(), Some("0.2.30"));
        assert_eq!(normalize_release_tag("  v0.2.30  ").as_deref(), Some("0.2.30"));
        assert_eq!(
            normalize_release_tag("v0.2.31-beta.2").as_deref(),
            Some("0.2.31-beta.2")
        );
        assert_eq!(
            normalize_release_tag("v1.0.0-alpha+001").as_deref(),
            Some("1.0.0-alpha+001")
        );
        // 两段号历史上出现过，别当解析失败。
        assert_eq!(normalize_release_tag("v0.2").as_deref(), Some("0.2"));
    }

    #[test]
    fn rejects_shell_and_url_metacharacters() {
        // 这一组是「前缀校验拦不住」的形状：都长得像 tag，但带元字符。
        for bad in [
            "v0.2.31&echo.pwned",
            "v0.2.31|calc",
            "v0.2.31>out.txt",
            "v0.2.31^&x",
            "v0.2.31%USERPROFILE%",
            "v0.2.31\" & start cmd",
            "v0.2.31 /c calc",
            "v0.2.31`id`",
            "v0.2.31\nrc.2",
            "https://evil.example/x",
            "../../etc/passwd",
        ] {
            assert_eq!(normalize_release_tag(bad), None, "不该放行 {:?}", bad);
        }
    }

    #[test]
    fn rejects_malformed_tags() {
        for bad in [
            "", "   ", "v", "v.", "v..", "0..2", "0.2.", "0.2.x", "0.2.31-", "0.2.31+",
            "nightly", "0.2.31!", "0.2.31_beta", "9".repeat(80).as_str(),
        ] {
            assert_eq!(normalize_release_tag(bad), None, "should reject {:?}", bad);
        }
    }
}
