//! Ticket Tracker: a local desktop app for juggling scheduling cases.

pub mod audio;
pub mod commands;
pub mod db;
pub mod demo;
pub mod error;
pub mod matching;
pub mod memo;
pub mod models;
pub mod ollama;
pub mod plan;
pub mod rules;
mod secret;
pub mod settings;
pub mod updater;
pub mod voice;
pub mod wellsky;
pub mod whisper;

use std::collections::HashSet;
use std::path::PathBuf;
use std::str::FromStr;
use std::sync::Mutex;
use std::time::Duration;

use chrono::Utc;
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager, WindowEvent};
use tauri_plugin_global_shortcut::{GlobalShortcutExt, Shortcut, ShortcutState};
use tauri_plugin_notification::NotificationExt;

use crate::db::Store;
use crate::matching::{suggest_tickets, Person, Role};
use crate::memo::MemoDraft;
use crate::rules::normalize_name;
use crate::settings::Settings;
use crate::voice::{Mode, Voice};

/// Everything the commands share.
pub struct AppState {
    pub store: Store,
    pub voice: Voice,
    pub data_dir: PathBuf,
    wellsky_cache: Mutex<Option<(String, String, Vec<Person>)>>,
}

impl AppState {
    pub fn new(store: Store, data_dir: PathBuf) -> Self {
        AppState {
            store,
            voice: Voice::default(),
            data_dir,
            wellsky_cache: Mutex::new(None),
        }
    }

    /// People from WellSky plus everyone on open tickets, without repeats.
    pub fn people(&self) -> Vec<Person> {
        let mut people = self.wellsky_people().unwrap_or_default();
        if let Ok(tickets) = self.store.active_tickets() {
            for t in tickets {
                if let Some(name) = t.client_name {
                    people.push(Person {
                        person_ref: t.client_ref,
                        name,
                        phone: None,
                        role: Role::Client,
                    });
                }
            }
        }
        if let Ok(cands) = self.store.candidates_for_active() {
            for c in cands {
                people.push(Person {
                    person_ref: c.caregiver_ref,
                    name: c.caregiver_name,
                    phone: c.phone,
                    role: Role::Caregiver,
                });
            }
        }
        let mut seen = HashSet::new();
        people.retain(|p| seen.insert((normalize_name(&p.name), p.role as u8)));
        people
    }

    /// Reads WellSky people once per path and query, then reuses them.
    pub fn wellsky_people(&self) -> error::AppResult<Vec<Person>> {
        let settings = self.store.settings()?;
        let key = (
            settings.wellsky_db_path.clone(),
            settings.wellsky_people_query.clone(),
        );
        let mut cache = self.wellsky_cache.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((p, q, people)) = cache.as_ref() {
            if *p == key.0 && *q == key.1 {
                return Ok(people.clone());
            }
        }
        let people = wellsky::load_people(&key.0, &key.1)?;
        *cache = Some((key.0, key.1, people.clone()));
        Ok(people)
    }

    pub fn forget_wellsky_cache(&self) {
        *self.wellsky_cache.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    /// Fills a confirm-card draft from a transcript or typed memo.
    pub fn build_draft(
        &self,
        settings: &Settings,
        transcript: &str,
        people: &[Person],
    ) -> MemoDraft {
        let mut draft = memo::parse_local(transcript, people);
        if settings.ollama_enabled {
            draft = ollama::fill(draft, settings, people);
        }
        let tickets = self.store.active_tickets().unwrap_or_default();
        let cands = self.store.candidates_for_active().unwrap_or_default();
        draft.ticket_matches = suggest_tickets(
            draft.contact_name.as_deref(),
            draft.client_name.as_deref(),
            &tickets,
            &cands,
        );
        draft
    }
}

/// Registers the two hotkeys from the settings, replacing any old ones.
pub fn register_shortcuts(app: &AppHandle, settings: &Settings) -> Result<(), String> {
    let gs = app.global_shortcut();
    let _ = gs.unregister_all();
    let ptt = Shortcut::from_str(&settings.ptt_shortcut).map_err(|e| {
        format!(
            "The push-to-talk hotkey '{}' isn't valid: {e}",
            settings.ptt_shortcut
        )
    })?;
    let typed = Shortcut::from_str(&settings.type_shortcut).map_err(|e| {
        format!(
            "The type-a-memo hotkey '{}' isn't valid: {e}",
            settings.type_shortcut
        )
    })?;
    gs.register(ptt).map_err(|e| {
        format!(
            "Windows wouldn't give the app {}: {e}",
            settings.ptt_shortcut
        )
    })?;
    gs.register(typed).map_err(|e| {
        format!(
            "Windows wouldn't give the app {}: {e}",
            settings.type_shortcut
        )
    })?;
    Ok(())
}

fn on_shortcut(app: &AppHandle, shortcut: &Shortcut, state: ShortcutState) {
    let app_state = app.state::<AppState>();
    let Ok(settings) = app_state.store.settings() else {
        return;
    };
    let is = |text: &str| Shortcut::from_str(text).is_ok_and(|s| s == *shortcut);

    if is(&settings.ptt_shortcut) {
        match (state, app_state.voice.mode()) {
            // The push-to-talk key also ends a call recording.
            (ShortcutState::Pressed, Some(Mode::Call)) => app_state.voice.stop(app, true),
            (ShortcutState::Pressed, None) => {
                if let Err(e) = app_state.voice.start(app, Mode::Memo, &settings) {
                    voice::show_main(app);
                    let _ = app.emit(
                        "voice-error",
                        serde_json::json!({ "message": e.to_string() }),
                    );
                }
            }
            (ShortcutState::Released, Some(Mode::Memo)) => app_state.voice.stop(app, true),
            _ => {}
        }
    } else if is(&settings.type_shortcut) && state == ShortcutState::Pressed {
        voice::show_main(app);
        let _ = app.emit("open-type-memo", ());
    }
}

/// Follow-up reminders every 30 seconds and transcript clean-up every hour.
fn start_background(app: AppHandle) {
    std::thread::spawn(move || {
        let mut ticks: u64 = 0;
        loop {
            let state = app.state::<AppState>();
            let now = Utc::now();
            if let Ok(settings) = state.store.settings() {
                if ticks % 120 == 0 {
                    match state
                        .store
                        .purge_transcripts(now, settings.transcript_retention_days)
                    {
                        Ok(n) if n > 0 => log::info!("cleared {n} old transcripts"),
                        Err(e) => log::warn!("transcript clean-up failed: {e}"),
                        _ => {}
                    }
                }
                if let Ok(due) = state.store.take_due_reminders(now) {
                    if !due.is_empty() {
                        let _ = app.emit("board-changed", ());
                    }
                    if settings.notifications_enabled {
                        for t in due {
                            let body = match t.waiting_on.as_deref() {
                                Some(who) => format!("Follow up with {who}."),
                                None => "Its follow-up time has come.".to_owned(),
                            };
                            let _ = app
                                .notification()
                                .builder()
                                .title(format!("Follow up: {}", t.title))
                                .body(body)
                                .show();
                        }
                    }
                }
            }
            ticks += 1;
            std::thread::sleep(Duration::from_secs(30));
        }
    });
}

fn build_tray(app: &AppHandle) -> tauri::Result<()> {
    let show = MenuItem::with_id(app, "show", "Open Ticket Tracker", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", "Quit", true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&show, &quit])?;
    let mut tray = TrayIconBuilder::with_id("main")
        .tooltip("Ticket Tracker")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id.as_ref() {
            "show" => voice::show_main(app),
            "quit" => {
                app.state::<AppState>().voice.shutdown();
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
                voice::show_main(tray.app_handle());
            }
        });
    if let Some(icon) = app.default_window_icon() {
        tray = tray.icon(icon.clone());
    }
    tray.build(app)?;
    Ok(())
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        // A second launch (say, the desktop shortcut again) brings back the
        // open window instead of starting another copy.
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            voice::show_main(app);
        }))
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .manage(updater::PendingUpdate::default())
        .plugin(
            tauri_plugin_global_shortcut::Builder::new()
                .with_handler(|app, shortcut, event| on_shortcut(app, shortcut, event.state))
                .build(),
        )
        .setup(|app| {
            // Local app data is never synced by OneDrive.
            let data_dir = app.path().app_local_data_dir()?;
            std::fs::create_dir_all(&data_dir)?;
            voice::sweep_temp_audio(&data_dir);

            let key =
                secret::database_key().map_err(|e| -> Box<dyn std::error::Error> { e.into() })?;
            let store = Store::open(&data_dir.join("tickets.db"), key.as_deref())?;
            if std::env::var_os("TT_DEMO").is_some() && store.active_tickets()?.is_empty() {
                demo::seed(&store, Utc::now())?;
            }
            let settings = store.settings()?;
            app.manage(AppState::new(store, data_dir));

            let handle = app.handle().clone();
            if let Err(e) = register_shortcuts(&handle, &settings) {
                log::warn!("{e}");
            }
            app.state::<AppState>()
                .voice
                .sync_wake_listener(&handle, &settings);
            build_tray(&handle)?;
            start_background(handle);
            Ok(())
        })
        .on_window_event(|window, event| {
            // Closing the main window keeps the app in the tray, so the
            // hotkeys and reminders keep working. Quit from the tray.
            if window.label() == "main" {
                if let WindowEvent::CloseRequested { api, .. } = event {
                    api.prevent_close();
                    let _ = window.hide();
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            commands::get_board,
            commands::start_phrase_recording,
            commands::stop_phrase_recording,
            updater::check_for_update,
            updater::install_update,
            commands::get_ticket,
            commands::create_ticket,
            commands::update_ticket,
            commands::set_status,
            commands::snooze,
            commands::log_event,
            commands::fork_ticket,
            commands::get_plans,
            commands::set_plan_step,
            commands::add_plan_step,
            commands::offer_caregiver,
            commands::update_event_note,
            commands::add_step,
            commands::set_step_done,
            commands::add_candidate,
            commands::set_candidate_status,
            commands::remove_candidate,
            commands::get_settings,
            commands::save_settings,
            commands::list_microphones,
            commands::parse_memo,
            commands::start_call_recording,
            commands::stop_recording,
            commands::voice_status,
            commands::end_of_day,
            commands::list_people,
            commands::test_wellsky,
            commands::test_ollama,
            commands::hide_window,
        ])
        .run(tauri::generate_context!())
        .expect("error while running Ticket Tracker");
}
