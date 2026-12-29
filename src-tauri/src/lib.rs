//! BiWrite desktop app: wires the engine to Tauri (commands, events, dialogs).

mod assist_commands;
mod ccauth;
mod clipboard;
mod commands;
mod disk_commands;
mod error;
mod exhibit;
mod figure_scene;
mod figures;
mod files;
mod glossary_commands;
mod image_fetch;
mod latex_commands;
mod latex_sync;
mod local_keys;
mod log_commands;
mod logging;
mod materials;
mod mirror_repair_commands;
mod pairing;
mod paper_view;
mod project_copy;
mod project_translate;
mod provider_state;
mod repair_commands;
mod request_log;
mod secrets;
mod settings;
mod settings_commands;
mod sink;
mod skills;
mod squeeze_commands;
mod state;
mod storage_commands;
mod tidy_commands;
mod tray;
mod updater;
mod windows;

#[cfg(test)]
mod disk_tests;
#[cfg(test)]
mod home_tests;
#[cfg(test)]
mod key_tests;
#[cfg(test)]
mod leak_tests;
#[cfg(test)]
mod pair_tests;
#[cfg(test)]
mod pdf_click_tests;
#[cfg(test)]
mod project_copy_tests;
#[cfg(test)]
mod unsaved_build_tests;
#[cfg(test)]
mod upgrade_tests;
#[cfg(test)]
mod window_tests;
#[cfg(test)]
mod workflow_tests;

use std::path::PathBuf;
use std::sync::Arc;

use biwrite_engine::{MemoryCache, MockTranslator, SqliteCache, TranslationCache};
use biwrite_providers::{PromptFiles, RequestObserver};
use tauri::{App, AppHandle, Manager, RunEvent, Runtime, Window, WindowEvent};

use crate::provider_state::Built;
use crate::request_log::RequestLog;
use crate::secrets::{Keychain, SecretStore};
use crate::settings::Paths;
use crate::sink::TauriSink;
use crate::state::AppState;

/// The label of the window BiWrite opens with.
pub(crate) const MAIN_WINDOW: &str = "main";

pub fn run() {
    // First, so even failures before setup (e.g. no WebView2) are reported.
    logging::init();
    // Files the system sends before setup wait here.
    let builder = tauri::Builder::default()
        .manage(windows::Pending::default())
        .manage(exhibit::Exhibits::default());
    // First, so a second launch goes no further than handing over: its
    // files (Explorer's Open with) open in windows, else the running BiWrite
    // is shown.
    #[cfg(not(target_os = "macos"))]
    let builder = builder.plugin(tauri_plugin_single_instance::init(|app, args, cwd| {
        let files = windows::file_args(
            args.into_iter().skip(1).map(std::ffi::OsString::from),
            std::path::Path::new(&cwd),
        );
        if files.is_empty() {
            tray::show_window(app);
        } else {
            windows::open_all(app, files);
        }
    }));
    let app = builder
        .plugin(tauri_plugin_dialog::init())
        .setup(|app| {
            let log_dir = app.path().app_log_dir().ok();
            if let Some(dir) = &log_dir {
                logging::attach_dir(dir.clone());
            }
            log::info!(
                "BiWrite {} starting ({} {})",
                env!("CARGO_PKG_VERSION"),
                std::env::consts::OS,
                std::env::consts::ARCH
            );
            let config_dir = app.path().app_config_dir()?;
            let mut paths = Paths::in_dir(&config_dir);
            paths.logs = log_dir;
            settings::ensure_prompt_files(&paths.prompts);
            let settings = settings::load(&paths.settings);
            // The keys in a file only the user reads, by default (no
            // keychain prompt at start), else in the keychain.
            let secrets: Arc<dyn SecretStore> = Arc::new(local_keys::KeyFile::new(
                config_dir.join("keys.json"),
                Arc::new(Keychain),
                settings.keys_in_file,
            ));
            let request_log = Arc::new(RequestLog::new(
                settings.request_log,
                request_log_file(app),
                Arc::new(TauriSink::new(app.handle().clone())),
            ));
            let built = initial_translator(&settings, &secrets, &paths, request_log.clone());
            log::info!("provider: {}", settings::label(&settings.active().config));
            let (cache, cache_path) = open_cache(app);
            paths.cache = cache_path;
            let active_id = settings.active().config.id.clone();
            let skills = skills::SkillStore::new(
                app.path()
                    .resource_dir()
                    .ok()
                    .map(|d| d.join("resources/skills/research-builder")),
                app.path()
                    .app_data_dir()
                    .ok()
                    .map(|d| d.join("skills/research-builder")),
            );
            let latex = latex_commands::LatexState::new(
                app.path()
                    .resource_dir()
                    .map(|d| d.join("resources/templates"))
                    .unwrap_or_default(),
                app.path()
                    .app_data_dir()
                    .map(|d| d.join("templates"))
                    .unwrap_or_default(),
            );
            let state = Arc::new(AppState::new(
                Arc::clone(&built.translator),
                cache,
                settings,
                paths,
                secrets,
                request_log,
                skills,
                latex,
            ));
            let main = state.open_document(app.handle(), MAIN_WINDOW);
            let close_to_tray = state.settings().close_to_tray;
            match tray::Tray::build(app, close_to_tray) {
                Ok(tray) => {
                    app.manage(tray);
                }
                Err(e) => log::error!("no tray icon: {e}"),
            }
            if let Some(http) = &built.http {
                state.squeeze.join(state.settings().active(), http);
            }
            state.set_translation_http(active_id, built.http);
            // `biwrite paper.tex notes.md` (and Explorer's Open with): the
            // first file in this window, the others in windows of their own.
            let cwd = std::env::current_dir().unwrap_or_default();
            let mut files = windows::file_args(std::env::args_os().skip(1), &cwd).into_iter();
            if let Some(path) = files.next() {
                match main.load_path_blocking(path) {
                    Ok(()) => {
                        if let Some(window) = app.get_webview_window(MAIN_WINDOW) {
                            window.set_title(&main.file().window_title())?;
                        }
                    }
                    Err(e) => log::error!("{e}"),
                }
            }
            app.manage(state);
            let mut later: Vec<PathBuf> = files.collect();
            later.extend(app.state::<windows::Pending>().take());
            windows::open_all(app.handle(), later);
            squeeze_commands::spawn_keeper(app.handle().clone());
            Ok(())
        })
        .on_page_load(|webview, payload| {
            if matches!(payload.event(), tauri::webview::PageLoadEvent::Started) {
                page_started(webview);
            }
        })
        .on_window_event(on_window_event)
        .invoke_handler(tauri::generate_handler![
            commands::get_session,
            commands::open_file,
            windows::new_window,
            commands::save_file,
            commands::save_file_as,
            project_copy::save_project_as,
            commands::update_document,
            commands::set_mode,
            commands::retranslate_segment,
            commands::retranslate_all,
            commands::translate_held,
            commands::source_sentences,
            commands::set_auto_translate,
            commands::set_dirty,
            commands::swap_languages,
            commands::retarget_language,
            commands::continue_translation,
            commands::open_link,
            commands::open_manual,
            disk_commands::check_disk,
            disk_commands::disk_diff,
            disk_commands::ignore_disk,
            disk_commands::reload_document,
            disk_commands::adopt_disk,
            disk_commands::reopen_file,
            disk_commands::reload_mirror,
            ccauth::ccauth_scan,
            ccauth::ccauth_import,
            ccauth::ccauth_cancel,
            ccauth::ccauth_link,
            settings_commands::get_settings,
            settings_commands::save_provider,
            settings_commands::delete_provider,
            settings_commands::set_api_key,
            settings_commands::add_api_keys,
            settings_commands::export_api_keys,
            settings_commands::import_api_keys,
            settings_commands::remove_api_key,
            settings_commands::clear_api_key,
            settings_commands::key_status,
            settings_commands::list_api_keys,
            settings_commands::rename_api_key,
            settings_commands::replace_api_key,
            settings_commands::test_api_key,
            squeeze_commands::squeeze_status,
            squeeze_commands::squeeze_start,
            squeeze_commands::squeeze_stop,
            squeeze_commands::squeeze_resume_key,
            settings_commands::set_batch_size,
            settings_commands::set_translate_delay,
            settings_commands::set_match_pool,
            settings_commands::set_assistant_provider,
            settings_commands::set_active_provider,
            settings_commands::test_provider,
            settings_commands::list_provider_models,
            settings_commands::set_concurrency,
            settings_commands::set_doc_note,
            settings_commands::get_prompt,
            settings_commands::save_prompt,
            settings_commands::reveal_prompts,
            storage_commands::get_cache,
            storage_commands::clear_cache,
            storage_commands::reveal_logs,
            glossary_commands::get_glossary,
            glossary_commands::close_glossary,
            glossary_commands::set_glossary_dirty,
            glossary_commands::acknowledge_glossary_close,
            glossary_commands::answer_glossary_close,
            glossary_commands::save_glossary,
            glossary_commands::import_glossary,
            glossary_commands::export_glossary,
            glossary_commands::export_bilingual,
            assist_commands::assist_start,
            assist_commands::assist_cancel,
            assist_commands::figure_pdf,
            assist_commands::figure_save,
            materials::materials_get,
            materials::materials_reveal,
            materials::materials_list,
            materials::materials_text,
            materials::materials_image,
            materials::materials_pdf,
            materials::materials_pptx,
            materials::attach_image_data,
            repair_commands::assist_fix,
            repair_commands::assist_check,
            repair_commands::assist_check_cancel,
            mirror_repair_commands::assist_fix_mirror,
            mirror_repair_commands::assist_apply_mirror_fix,
            mirror_repair_commands::assist_revert_mirror_fix,
            tidy_commands::assist_tidy,
            assist_commands::assist_offer,
            assist_commands::attach_image,
            assist_commands::load_reference,
            assist_commands::drop_attachment,
            assist_commands::get_skill,
            assist_commands::update_skill,
            assist_commands::choose_skill_folder,
            assist_commands::reset_skill_folder,
            assist_commands::reveal_skill,
            latex_commands::latex_status,
            latex_commands::latex_set_compile_on_save,
            latex_commands::latex_choose_bin,
            latex_commands::latex_reset_bin,
            latex_commands::latex_project,
            latex_commands::latex_files,
            latex_commands::latex_reveal_file,
            paper_view::latex_sources,
            latex_commands::latex_open,
            latex_commands::latex_open_folder,
            latex_commands::latex_compile,
            latex_commands::latex_cancel,
            latex_commands::latex_pdf,
            latex_commands::latex_reveal_pdf,
            latex_commands::latex_save_pdf,
            latex_commands::latex_export_tex,
            latex_commands::latex_save_flat,
            paper_view::latex_paper,
            project_translate::project_translate_start,
            project_translate::project_translate_stop,
            project_translate::project_translate_status,
            image_fetch::latex_missing_images,
            image_fetch::latex_download_images,
            project_copy::latex_export_project,
            latex_commands::latex_inverse,
            latex_commands::latex_forward,
            latex_commands::latex_locate,
            latex_commands::latex_goto,
            latex_commands::latex_templates,
            latex_commands::latex_new_paper,
            latex_commands::latex_import_template,
            latex_commands::latex_export_template,
            latex_commands::latex_delete_template,
            latex_commands::latex_reveal_templates,
            exhibit::exhibit_show,
            exhibit::exhibit_get,
            exhibit::exhibit_data,
            exhibit::exhibit_reveal,
            exhibit::exhibit_pin,
            exhibit::exhibit_pop,
            exhibit::exhibit_dock,
            exhibit::exhibit_close,
            pairing::import_mirror,
            pairing::save_translation,
            pairing::close_mirror,
            pairing::write_mirror,
            updater::list_releases,
            updater::install_release,
            updater::update_progress,
            updater::relaunch,
            settings_commands::set_check_updates,
            settings_commands::set_keep_alive,
            settings_commands::set_keep_alive_forever,
            settings_commands::set_keep_alive_rejoin,
            settings_commands::set_keep_alive_failure_limit,
            settings_commands::set_keys_in_file,
            settings_commands::set_key_ignored,
            settings_commands::set_pacing,
            settings_commands::set_squeeze_effort,
            settings_commands::copy_api_key,
            settings_commands::set_assisted_apply,
            settings_commands::set_close_to_tray,
            settings_commands::set_tray_language,
            log_commands::get_request_log,
            log_commands::set_request_log,
            log_commands::clear_request_log,
            log_commands::reveal_request_log,
        ])
        .build(tauri::generate_context!());

    match app {
        Ok(app) => app.run(on_run_event),
        Err(e) => {
            log::error!("BiWrite failed to start: {e}");
            std::process::exit(1);
        }
    }
}

/// The active provider's translator (keys are read lazily, on first use);
/// the mock if it can't be built.
fn initial_translator(
    settings: &settings::AppSettings,
    secrets: &Arc<dyn SecretStore>,
    paths: &Paths,
    observer: Arc<dyn RequestObserver>,
) -> Built {
    let prompts = Arc::new(PromptFiles {
        dir: paths.prompts.clone(),
    });
    provider_state::translator_for(settings.active(), secrets, prompts, observer).unwrap_or_else(
        |e| {
            log::warn!("provider unavailable ({e}); using the mock translator");
            Built {
                translator: Arc::new(MockTranslator::for_documents()),
                http: None,
            }
        },
    )
}

/// `requests.jsonl` in the app data folder, if the folder is available.
fn request_log_file(app: &App) -> Option<PathBuf> {
    let dir = app.path().app_data_dir().ok()?;
    std::fs::create_dir_all(&dir).ok()?;
    Some(dir.join("requests.jsonl"))
}

/// The persistent translation cache in the app data folder (and its path);
/// falls back to an in-memory cache (with a warning) so the app still works
/// if it can't open.
fn open_cache(app: &App) -> (Arc<dyn TranslationCache>, Option<PathBuf>) {
    let opened = app
        .path()
        .app_data_dir()
        .map_err(|e| e.to_string())
        .and_then(|dir| {
            std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
            let path = dir.join("cache.sqlite3");
            let cache = SqliteCache::open(&path).map_err(|e| e.to_string())?;
            Ok((cache, path))
        });
    match opened {
        Ok((cache, path)) => (Arc::new(cache), Some(path)),
        Err(e) => {
            log::warn!("translation cache unavailable ({e}); using a temporary one");
            (Arc::new(MemoryCache::default()), None)
        }
    }
}

/// A reload can skip Svelte's teardown. Clear the old panel before the
/// new page starts making requests, even if its initialization fails.
fn page_started<R: Runtime>(webview: &tauri::Webview<R>) {
    if let Some(state) = webview.try_state::<Arc<AppState>>()
        && let Some(doc) = state.document(webview.label())
    {
        doc.reset_glossary_draft();
    }
}

/// Closing the last window shown hides it in the tray (the setting);
/// closing a window asks first about its unsaved changes. A window gone
/// takes its document along, its work stopped.
fn on_window_event<R: Runtime>(window: &Window<R>, event: &WindowEvent) {
    let Some(state) = window.try_state::<Arc<AppState>>() else {
        return;
    };
    // A figure's window has no document: it just closes.
    if exhibit::is_viewer(window.label()) {
        if matches!(event, WindowEvent::Destroyed) {
            exhibit::closed(window.app_handle(), window.label());
        }
        return;
    }
    let api = match event {
        WindowEvent::CloseRequested { api, .. } => api,
        WindowEvent::Focused(true) => {
            state.set_focused(window.label());
            return;
        }
        WindowEvent::Destroyed => {
            exhibit::closed(window.app_handle(), window.label());
            if let Some(doc) = state.forget(window.label()) {
                doc.shut_down();
            }
            return;
        }
        _ => return,
    };
    // Minimized, a window is still there (in the Dock or the taskbar).
    let others_shown = windows::document_windows(window.app_handle())
        .iter()
        .filter(|w| w.label() != window.label())
        .any(|w| w.is_visible().unwrap_or(false) || w.is_minimized().unwrap_or(false));
    let to_tray = !others_shown
        && state.settings().close_to_tray
        && window.try_state::<tray::Tray>().is_some();
    close_requested(window, to_tray, || api.prevent_close());
}

fn close_requested<R: Runtime>(window: &Window<R>, to_tray: bool, prevent: impl FnOnce()) {
    if to_tray {
        prevent();
        exhibit::close_windows_of(window.app_handle(), window.label());
        tray::hide_window(window);
        return;
    }
    let state = window.state::<Arc<AppState>>();
    let Some(doc) = state.document(window.label()) else {
        return;
    };
    if glossary_commands::focus_pending(window.app_handle(), &doc, false) {
        prevent();
        return;
    }
    // A fresh window close cannot use a provisional answer given to Quit
    // while another document's native dialog is still open.
    doc.glossary_draft().confirmed = false;
    if doc.needs_close_confirmation() {
        prevent();
        finish_close(window);
    }
}

/// Recheck the document after the panel answers, and vice versa.
fn finish_close<R: Runtime>(window: &Window<R>) {
    let state = window.state::<Arc<AppState>>();
    let Some(doc) = state.document(window.label()) else {
        return;
    };
    if doc.glossary_draft().needs_confirmation() {
        glossary_commands::ask_to_close(window.app_handle(), &doc, false);
        return;
    }
    if !doc.needs_close_confirmation() {
        if let Err(e) = window.destroy() {
            doc.withdraw_discards();
            log::error!("failed to close window: {e}");
        }
        return;
    }
    let target = window.clone();
    files::ask_discard(
        window.app_handle(),
        Some(window),
        files::Unsaved::Documents(&[]),
        move |discard| {
            if discard {
                doc.confirm_discard_on_close();
                finish_close(&target);
            } else {
                doc.withdraw_discards();
            }
        },
    );
}

fn exit_requested<R: Runtime>(app: &AppHandle<R>, prevent: impl FnOnce()) {
    if app
        .try_state::<Arc<AppState>>()
        .is_some_and(|s| s.needs_quit_confirmation())
    {
        prevent();
        tray::quit_app(app);
    }
}

/// Ask before quitting (e.g. Cmd+Q) with unsaved changes, with the window
/// shown even if it was hidden in the tray. A click on the Dock icon brings
/// a hidden window back.
fn on_run_event(app: &AppHandle, event: RunEvent) {
    match event {
        RunEvent::ExitRequested { api, .. } => exit_requested(app, || api.prevent_exit()),
        // Finder's Open With, a file dropped on the Dock icon, `open -a`.
        #[cfg(target_os = "macos")]
        RunEvent::Opened { urls } => {
            let files = urls
                .into_iter()
                .filter_map(|url| url.to_file_path().ok())
                .collect();
            if app.try_state::<Arc<AppState>>().is_some() {
                windows::open_all(app, files);
            } else {
                app.state::<windows::Pending>().add(files);
            }
        }
        #[cfg(target_os = "macos")]
        RunEvent::Reopen {
            has_visible_windows: false,
            ..
        } => tray::show_window(app),
        _ => {}
    }
}
