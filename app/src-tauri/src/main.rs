#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
//! Ant Code desktop app: the page in `app/src`, ant-core behind it.

mod changes;
mod schedule;
mod engine;
mod files;
mod git_tool;
mod settings_ui;
mod skills;

use tauri::Manager;

fn main() {
    tauri::Builder::default()
        .manage(engine::Bridge::default())
        .manage(schedule::Scheduler::default())
        .setup(|app| {
            schedule::start(app.handle());
            Ok(())
        })
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .invoke_handler(tauri::generate_handler![
            engine::codex_connect,
            engine::codex_request,
            engine::codex_respond,
            engine::codex_pending,
            engine::codex_disconnect,
            engine::engine_version,
            skills::skill_save,
            files::open_local_file,
            changes::git_changes,
            settings_ui::settings_get,
            settings_ui::settings_put,
            settings_ui::rules_read,
            settings_ui::rules_save,
            settings_ui::settings_test,
            settings_ui::provider_save,
            settings_ui::provider_remove,
            settings_ui::provider_key_remove,
            settings_ui::models_list,
            schedule::schedules_list,
            schedule::schedule_save,
            schedule::schedule_remove,
            schedule::schedule_run_now,
        ])
        .build(tauri::generate_context!())
        .expect("could not start Ant Code")
        .run(|app, event| {
            if matches!(event, tauri::RunEvent::Exit) {
                tauri::async_runtime::block_on(engine::disconnect(&app.state::<engine::Bridge>()));
            }
        });
}
