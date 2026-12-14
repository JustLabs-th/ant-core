#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
//! Ant Code desktop app: the page in `app/src`, the bundled Codex behind it, signed in through ant-queen.

mod changes;
mod codex;
mod codex_changes;
mod codex_gateway;
mod company;
mod engine;
mod files;
mod git_tool;
mod home;
mod job;
mod lessons;
mod schedule;
mod skills;
mod updater;
mod worker_link;

use tauri::Manager;

fn main() {
    let home = home::ant_home().unwrap_or_else(|e| {
        eprintln!("Ant Code cannot start: {e}");
        std::process::exit(1);
    });
    company::set_defaults(company::Defaults::for_this_machine());
    company::use_token_store(std::sync::Arc::new(company::OsTokenStore));
    job::kill_children_on_exit();
    git_tool::add_bundled_to_path();
    let lock = schedule::Lock::default();
    tauri::Builder::default()
        .manage(codex::Codex::default())
        .manage(worker_link::WorkerLinks::default())
        .manage(schedule::Schedules { home: home.clone(), lock: lock.clone() })
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .setup(move |app| {
            schedule::start_clock(app.handle().clone(), home, lock);
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            updater::update_check,
            updater::update_install,
            engine::codex_connect,
            engine::codex_request,
            engine::codex_respond,
            engine::codex_pending,
            engine::codex_disconnect,
            engine::engine_version,
            engine::skill_save,
            engine::skill_read,
            engine::skill_write,
            engine::lessons_list,
            engine::lesson_remove,
            engine::lesson_update,
            files::open_local_file,
            changes::git_changes,
            company::commands::company_status,
            company::commands::company_sign_in_start,
            company::commands::company_sign_in_finish,
            company::commands::company_sign_in_cancel,
            company::commands::company_sign_out,
            company::commands::company_connectors,
            company::commands::company_connector_connect,
            company::commands::company_connector_disconnect,
            company::commands::jobs_list,
            company::commands::jobs_create,
            company::commands::jobs_update,
            company::commands::jobs_run,
            company::commands::jobs_set_enabled,
            company::commands::jobs_delete,
            company::commands::jobs_runs,
            company::commands::jobs_new_secret,
            schedule::schedules_list,
            schedule::schedule_save,
            schedule::schedule_remove,
            schedule::schedule_run_now,
            worker_link::commands::worker_list,
            worker_link::commands::worker_connect,
            worker_link::commands::worker_request,
            worker_link::commands::worker_open,
            worker_link::commands::worker_turn,
            worker_link::commands::worker_interrupt,
            worker_link::commands::worker_answer,
            worker_link::commands::worker_close,
        ])
        .build(tauri::generate_context!())
        .expect("could not start Ant Code")
        .run(|app, event| {
            if matches!(event, tauri::RunEvent::Exit) {
                // Stop Codex, but never let that keep the app alive: a turn stuck holding a lock used to leave
                // ant-app.exe running with no window.
                let codex = app.state::<codex::Codex>();
                // The timer has to be made inside the runtime, so in the async block.
                let done = tauri::async_runtime::block_on(async {
                    tokio::time::timeout(std::time::Duration::from_secs(3), codex.disconnect()).await
                });
                if done.is_err() {
                    eprintln!("ant: shutting down took too long; exiting anyway");
                }
            }
        });
}
