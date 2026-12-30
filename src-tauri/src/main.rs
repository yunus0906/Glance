#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod api;
mod app_state;
mod bing_translate;
mod builtin_translate;
mod capture;
mod capture_hotkey;
mod capture_window;
mod commands;
mod config;
mod error;
mod google_translate;
mod llm_translate;
mod models;
mod popup_shortcut;
mod self_test;
mod startup;
mod translate_engine;

use std::path::PathBuf;

use api::YoudaoClient;
use app_state::SharedState;
use bing_translate::BingTranslateClient;
use builtin_translate::BuiltinTranslateClient;
use llm_translate::LlmTranslateClient;
use commands::{
    begin_capture, begin_copy_capture, cancel_capture, capture_debug_log, check_update,
    clear_history, close_overlay, control_main_window, hide_window, list_history,
    load_capture_payload, load_overlay_payload, load_settings, main_window_metrics,
    open_release_page, resize_main_window, save_settings, set_pin_on_top, show_overlay,
    start_capture_translate, submit_capture_selection, take_pending_focus_input,
    test_llm_connection, translate_text,
};
use config::ConfigStore;
use models::TranslatorSettings;
use translate_engine::TextTranslator;
use tauri::{
    image::Image,
    menu::{MenuBuilder, MenuItemBuilder},
    tray::TrayIconBuilder,
    Manager,
};
use tauri_plugin_autostart::MacosLauncher;
use tracing_subscriber::EnvFilter;

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::from_default_env().add_directive("info".parse().unwrap()))
        .init();

    if self_test::should_run_capture_self_test() {
        match self_test::run_capture_self_test() {
            Ok(result) => {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&result)
                        .expect("capture self test result should serialize")
                );
                return;
            }
            Err(err) => {
                eprintln!("capture self test failed: {err}");
                std::process::exit(1);
            }
        }
    }

    if self_test::should_run_capture_smoke_test() {
        match self_test::run_capture_smoke_test() {
            Ok(result) => {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&result)
                        .expect("capture smoke test result should serialize")
                );
                return;
            }
            Err(err) => {
                eprintln!("capture smoke test failed: {err}");
                std::process::exit(1);
            }
        }
    }

    let app = tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, args, _cwd| {
            if !startup::is_silent_launch(args) {
                show_main_window(app);
            }
        }))
        .plugin(tauri_plugin_autostart::init(
            MacosLauncher::LaunchAgent,
            // Launch silently on boot: the autostart entry runs the app with this
            // flag so the main window stays hidden (tray only) on OS startup.
            Some(vec![startup::SILENT_START_ARG]),
        ))
        .plugin(tauri_plugin_global_shortcut::Builder::new().build())
        .setup(|app| {
            let base_dir = app
                .path()
                .app_data_dir()
                .unwrap_or_else(|_| PathBuf::from(".").join(".glance"));

            let app_handle = app.handle().clone();
            tauri::async_runtime::block_on(async {
                let config_store = ConfigStore::new(base_dir);
                config_store.ensure().await?;
                let settings = config_store
                    .load_settings()
                    .await
                    .unwrap_or_else(|_| TranslatorSettings::default());

                commands::apply_autostart(&app_handle, settings.autostart);
                commands::apply_hotkey(&app_handle, &settings.hotkey);
                if let Some(ref popup) = settings.popup_shortcut {
                    commands::apply_popup_shortcut(&app_handle, popup);
                }
                commands::apply_copy_hotkey(&app_handle, &settings.copy_hotkey);

                // ── HTTP clients ────────────────────────────────────────────────
                // General client for Youdao
                let mut general_headers = reqwest::header::HeaderMap::new();
                general_headers.insert(reqwest::header::ACCEPT, "*/*".parse().unwrap());
                general_headers.insert(reqwest::header::ACCEPT_LANGUAGE, "zh-CN,zh;q=0.9,en;q=0.8".parse().unwrap());

                let general_http = std::sync::Arc::new(
                    reqwest::Client::builder()
                        .user_agent("Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0.0.0 Safari/537.36")
                        .default_headers(general_headers)
                        .build()?,
                );

                // Bing client with Bing-specific headers
                let mut bing_headers = reqwest::header::HeaderMap::new();
                bing_headers.insert(reqwest::header::ACCEPT, "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8".parse().unwrap());
                bing_headers.insert(reqwest::header::ACCEPT_LANGUAGE, "zh-CN,zh;q=0.9,en;q=0.8".parse().unwrap());
                bing_headers.insert(reqwest::header::ORIGIN, "https://cn.bing.com".parse().unwrap());

                let bing_http = std::sync::Arc::new(
                    reqwest::Client::builder()
                        .user_agent("Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0.0.0 Safari/537.36")
                        .default_headers(bing_headers)
                        .redirect(reqwest::redirect::Policy::none())
                        .build()?,
                );

                let api_client = YoudaoClient::new(general_http);
                let bing_client = BingTranslateClient::new(bing_http);
                let builtin_client = BuiltinTranslateClient::new();
                let llm_client = LlmTranslateClient::new()?;
                let text_translator = TextTranslator::new(bing_client, builtin_client, llm_client);
                app_handle.manage(SharedState::new(
                    config_store,
                    settings,
                    api_client,
                    text_translator,
                ));
                Ok::<(), error::AppError>(())
            })?;

            // ── System tray ──────────────────────────────────────────────
            let icon = Image::from_bytes(include_bytes!("../icons/icon.png"))?;

            let show = MenuItemBuilder::with_id("show", "显示窗口").build(app)?;
            let capture_translate = MenuItemBuilder::with_id("capture_translate", "截图翻译").build(app)?;
            let quit = MenuItemBuilder::with_id("quit", "退出").build(app)?;
            let menu = MenuBuilder::new(app).items(&[&show, &capture_translate, &quit]).build()?;

            TrayIconBuilder::new()
                .icon(icon)
                .tooltip("Glance")
                .menu(&menu)
                .on_menu_event(|app, event| match event.id().as_ref() {
                    "show" => {
                        show_main_window(app);
                    }
                    "capture_translate" => {
                        start_capture_translate(app);
                    }
                    "quit" => {
                        app.exit(0);
                    }
                    _ => {}
                })
                .on_tray_icon_event(|tray, event| {
                    if let tauri::tray::TrayIconEvent::Click { button, .. } = event {
                        if button == tauri::tray::MouseButton::Left {
                            show_main_window(&tray.app_handle());
                        }
                    }
                })
                .build(app)?;

            // Silent startup: when launched via OS autostart the app is run with
            // `--minimized`, so it stays tray-only. The main window is built on
            // demand the first time it is shown (see commands::ensure_main_window),
            // so a normal launch creates it here.
            if startup::is_silent_launch(std::env::args_os()) {
                commands::hide_main_window_to_background(app.handle());
            } else {
                show_main_window(app.handle());
            }

            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            load_settings,
            save_settings,
            list_history,
            clear_history,
            begin_capture,
            begin_copy_capture,
            cancel_capture,
            load_capture_payload,
            submit_capture_selection,
            show_overlay,
            load_overlay_payload,
            close_overlay,
            translate_text,
            test_llm_connection,
            main_window_metrics,
            resize_main_window,
            set_pin_on_top,
            control_main_window,
            hide_window,
            take_pending_focus_input,
            capture_debug_log,
            check_update,
            open_release_page
        ])
        .build(tauri::generate_context!())
        .expect("failed to build tauri app");

    app.run(|_app_handle, _event| {
        match _event {
            #[cfg(target_os = "macos")]
            tauri::RunEvent::Reopen { .. } => show_main_window(_app_handle),
            // Closing the main window destroys it (and its webview) to free the
            // WebView2 processes; with no window left the event loop would
            // otherwise treat the app as finished. Keep running in the tray and
            // rebuild the window on demand. An explicit `app.exit` carries
            // `code: Some(..)` and still quits.
            tauri::RunEvent::ExitRequested { code: None, api, .. } => api.prevent_exit(),
            _ => {}
        }
    });
}

/// Shows the main window, rebuilding it when it was destroyed on close to the
/// tray. Window creation blocks until the event loop handles it, so it always
/// runs on a worker thread: calling it synchronously from a main-thread
/// callback (setup, tray, shortcuts, second launch) would deadlock the loop.
fn show_main_window(app: &tauri::AppHandle) {
    let app = app.clone();
    std::thread::spawn(move || show_main_window_now(&app));
}

fn show_main_window_now(app: &tauri::AppHandle) {
    #[cfg(target_os = "macos")]
    let _ = app.set_dock_visibility(true);

    match commands::ensure_main_window(app) {
        Ok(window) => {
            let _ = window.unminimize();
            let _ = window.show();
            let _ = window.set_focus();
            commands::note_main_window_shown(app, true);
        }
        Err(error) => tracing::warn!("创建主窗口失败：{error}"),
    }
}
