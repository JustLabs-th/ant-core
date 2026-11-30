#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
//! Ant Code desktop app: the page in `app/src`, ant-core behind it.

mod backend;
mod changes;
mod company;
mod schedule;
mod engine;
mod files;
mod git_tool;
mod job;
mod learning;
mod settings_ui;
mod skills;
mod updater;

use tauri::Manager;

fn main() {
    let home = engine::ant_home().unwrap_or_else(|e| {
        eprintln!("Ant Code cannot start: {e}");
        std::process::exit(1);
    });
    ant_core::company::set_defaults(ant_core::company_defaults!());
    ant_core::use_token_store(std::sync::Arc::new(ant_core::OsTokenStore));
    job::kill_children_on_exit();
    git_tool::add_bundled_to_path();
    tauri::Builder::default()
        .manage(ant_engine::Engine::new(home, std::sync::Arc::new(backend::CompanyBackend)))
        .manage(schedule::Scheduler::default())
        .setup(|app| {
            schedule::start(app.handle());
            Ok(())
        })
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .invoke_handler(tauri::generate_handler![
            updater::update_check,
            updater::update_install,
            engine::codex_connect,
            engine::codex_request,
            engine::codex_respond,
            engine::codex_pending,
            engine::codex_disconnect,
            engine::engine_version,
            skills::skill_save,
            files::open_local_file,
            changes::git_changes,
            company::company_status,
            company::company_sign_in_start,
            company::company_sign_in_finish,
            company::company_sign_in_cancel,
            company::company_sign_out,
            company::company_connectors,
            company::company_connector_connect,
            company::company_connector_disconnect,
            settings_ui::settings_get,
            settings_ui::settings_put,
            settings_ui::rules_read,
            settings_ui::rules_save,
            settings_ui::grants_list,
            settings_ui::grants_revoke,
            settings_ui::grants_clear,
            learning::lessons_list,
            learning::lesson_remove,
            learning::lesson_update,
            skills::skill_read,
            skills::skill_write,
            learning::skill_suggestions,
            schedule::schedules_list,
            schedule::schedule_save,
            schedule::schedule_remove,
            schedule::schedule_run_now,
        ])
        .build(tauri::generate_context!())
        .expect("could not start Ant Code")
        .run(|app, event| {
            if matches!(event, tauri::RunEvent::Exit) {
                // Stop running turns, but never let that keep the app alive: a turn
                // stuck holding a lock used to leave ant-app.exe running with no window.
                let bridge = app.state::<ant_engine::Engine>();
                // The timer has to be made inside the runtime, so in the async block.
                let done = tauri::async_runtime::block_on(async {
                    tokio::time::timeout(std::time::Duration::from_secs(3), bridge.disconnect()).await
                });
                if done.is_err() {
                    eprintln!("ant: shutting down took too long; exiting anyway");
                }
            }
        });
}
