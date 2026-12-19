//! The calls the front end can make.

use chrono::{DateTime, Local, TimeZone, Utc};
use serde::Serialize;
use tauri::{AppHandle, Manager, State};

use crate::error::{AppError, AppResult};
use crate::matching::Person;
use crate::memo::MemoDraft;
use crate::models::*;
use crate::rules::RuleSettings;
use crate::settings::Settings;
use crate::voice::{Mode, VoiceStatus};
use crate::AppState;

type Cmd<T> = Result<T, AppError>;

/// Runs blocking work (database, Ollama) off the UI thread.
async fn blocking<T, F>(app: AppHandle, f: F) -> Cmd<T>
where
    T: Send + 'static,
    F: FnOnce(&AppState) -> AppResult<T> + Send + 'static,
{
    tauri::async_runtime::spawn_blocking(move || f(&app.state::<AppState>()))
        .await
        .map_err(|e| AppError::Service(format!("Background task failed: {e}")))?
}

#[tauri::command]
pub fn get_board(state: State<'_, AppState>) -> Cmd<Board> {
    state.store.board(Utc::now())
}

#[tauri::command]
pub fn get_ticket(state: State<'_, AppState>, id: i64) -> Cmd<TicketDetail> {
    state.store.detail(id)
}

#[tauri::command]
pub fn create_ticket(state: State<'_, AppState>, ticket: NewTicket) -> Cmd<Ticket> {
    state.store.create_ticket(&ticket, Utc::now())
}

#[tauri::command]
pub fn update_ticket(state: State<'_, AppState>, ticket: Ticket) -> Cmd<Ticket> {
    state.store.update_ticket(&ticket)
}

#[tauri::command]
pub fn set_status(
    state: State<'_, AppState>,
    id: i64,
    status: Status,
    note: Option<String>,
) -> Cmd<Ticket> {
    state.store.set_status(id, status, note, Utc::now())
}

#[tauri::command]
pub fn snooze(state: State<'_, AppState>, id: i64, minutes: i64) -> Cmd<Ticket> {
    state.store.snooze(id, minutes, Utc::now())
}

#[tauri::command]
pub fn log_event(state: State<'_, AppState>, event: NewEvent) -> Cmd<TicketDetail> {
    let settings = state.store.settings()?;
    state
        .store
        .log_event(&event, Utc::now(), &RuleSettings::from(&settings))
}

/// Covers a ticket by moving a caregiver off another client's shift and
/// opens a linked ticket for the shift left behind.
#[tauri::command]
pub fn fork_ticket(state: State<'_, AppState>, ticket_id: i64, fork: Fork) -> Cmd<Ticket> {
    let settings = state.store.settings()?;
    state
        .store
        .fork(ticket_id, &fork, Utc::now(), &RuleSettings::from(&settings))
}

/// Every open ticket with its plan, most pressing first, and the arrows
/// between them.
#[tauri::command]
pub fn get_plans(state: State<'_, AppState>) -> Cmd<PlanBoard> {
    state.store.plans(Utc::now())
}

/// Adds a step of your own to a ticket's plan.
#[tauri::command]
pub fn add_plan_step(
    state: State<'_, AppState>,
    ticket_id: i64,
    text: String,
) -> Cmd<TicketDetail> {
    state.store.add_plan_step(ticket_id, &text)
}

/// Offers a caregiver who freed up in one case to other open cases.
#[tauri::command]
pub fn offer_caregiver(
    state: State<'_, AppState>,
    ticket_id: i64,
    offer: Offer,
) -> Cmd<TicketDetail> {
    state.store.offer(ticket_id, &offer, Utc::now())
}

/// Marks a plan step done, skipped or open again, or jumps ahead to it.
#[tauri::command]
pub fn set_plan_step(state: State<'_, AppState>, id: i64, mark: PlanMark) -> Cmd<TicketDetail> {
    state.store.set_plan_step(id, mark, Utc::now())
}

#[tauri::command]
pub fn update_event_note(state: State<'_, AppState>, id: i64, note: Option<String>) -> Cmd<()> {
    state.store.update_event_note(id, note)
}

#[tauri::command]
pub fn add_step(
    state: State<'_, AppState>,
    ticket_id: i64,
    text: String,
    due_at: Option<DateTime<Utc>>,
) -> Cmd<NextStep> {
    state
        .store
        .add_step(ticket_id, &text, due_at, StepMaker::User)
}

#[tauri::command]
pub fn set_step_done(state: State<'_, AppState>, id: i64, done: bool) -> Cmd<()> {
    state.store.set_step_done(id, done, Utc::now())
}

#[tauri::command]
pub fn add_candidate(
    state: State<'_, AppState>,
    ticket_id: i64,
    candidate: NewCandidate,
) -> Cmd<Candidate> {
    state.store.add_candidate(ticket_id, &candidate)
}

#[tauri::command]
pub fn set_candidate_status(
    state: State<'_, AppState>,
    id: i64,
    status: CandidateStatus,
) -> Cmd<()> {
    state.store.set_candidate_status(id, status)
}

#[tauri::command]
pub fn remove_candidate(state: State<'_, AppState>, id: i64) -> Cmd<()> {
    state.store.remove_candidate(id)
}

#[tauri::command]
pub fn get_settings(state: State<'_, AppState>) -> Cmd<Settings> {
    state.store.settings()
}

#[tauri::command]
pub fn save_settings(
    app: AppHandle,
    state: State<'_, AppState>,
    settings: Settings,
) -> Cmd<Settings> {
    let old = state.store.settings()?;
    // Check the hotkeys before saving, and put the old ones back if Windows
    // refuses the new ones.
    if let Err(e) = crate::register_shortcuts(&app, &settings) {
        let _ = crate::register_shortcuts(&app, &old);
        return Err(AppError::Invalid(e));
    }
    if let Err(e) = state.store.save_settings(&settings) {
        let _ = crate::register_shortcuts(&app, &old);
        return Err(e);
    }
    state.forget_wellsky_cache();
    if old.wake_command != settings.wake_command
        || old.greeting_phrase != settings.greeting_phrase
        || old.greeting_recording_enabled != settings.greeting_recording_enabled
        || old.agency_approved_recording != settings.agency_approved_recording
    {
        state.voice.sync_wake_listener(&app, &settings);
    }
    Ok(settings)
}

#[tauri::command]
pub fn list_microphones() -> Vec<String> {
    crate::audio::input_devices()
}

/// Reads a typed memo the same way a spoken one is read.
#[tauri::command]
pub async fn parse_memo(app: AppHandle, text: String) -> Cmd<MemoDraft> {
    blocking(app, move |state| {
        if text.trim().is_empty() {
            return Err(AppError::Invalid("Type what happened first.".into()));
        }
        let settings = state.store.settings()?;
        let people = state.people();
        Ok(state.build_draft(&settings, &text, &people))
    })
    .await
}

#[tauri::command]
pub fn start_call_recording(app: AppHandle, state: State<'_, AppState>) -> Cmd<()> {
    let settings = state.store.settings()?;
    state.voice.start(&app, Mode::Call, &settings)
}

/// Records the greeting from Settings. `settings` is the form as it stands,
/// so a microphone picked there is used before it's saved.
#[tauri::command]
pub fn start_phrase_recording(
    app: AppHandle,
    state: State<'_, AppState>,
    settings: Settings,
) -> Cmd<()> {
    state.voice.start(&app, Mode::Phrase, &settings)
}

/// Ends the greeting recording. With `keep`, returns the words heard, turned
/// into text on this computer; without it, throws the audio away.
#[tauri::command]
pub async fn stop_phrase_recording(
    app: AppHandle,
    settings: Settings,
    keep: bool,
) -> Cmd<Option<String>> {
    blocking(app, move |state| {
        state.voice.finish_phrase(&state.data_dir, &settings, keep)
    })
    .await
}

/// Stop keeps the recording and transcribes it; Discard throws it away.
#[tauri::command]
pub fn stop_recording(app: AppHandle, state: State<'_, AppState>, keep: bool) {
    state.voice.stop(&app, keep);
}

#[tauri::command]
pub fn voice_status(state: State<'_, AppState>) -> VoiceStatus {
    state.voice.status()
}

#[derive(Debug, Serialize)]
pub struct EndOfDay {
    pub open: Vec<BoardCard>,
    pub closed_today: Vec<Ticket>,
}

#[tauri::command]
pub fn end_of_day(state: State<'_, AppState>) -> Cmd<EndOfDay> {
    let now = Utc::now();
    let board = state.store.board(now)?;
    let midnight = Local::now()
        .date_naive()
        .and_hms_opt(0, 0, 0)
        .and_then(|d| Local.from_local_datetime(&d).earliest())
        .map_or(now, |d| d.with_timezone(&Utc));
    let mut open = board.overdue;
    open.extend(board.ready);
    open.extend(board.blocked);
    open.extend(board.working);
    Ok(EndOfDay {
        open,
        closed_today: state.store.closed_since(midnight)?,
    })
}

#[tauri::command]
pub async fn list_people(app: AppHandle) -> Cmd<Vec<Person>> {
    blocking(app, |state| Ok(state.people())).await
}

/// Tries the WellSky link and says how many people it found.
#[tauri::command]
pub async fn test_wellsky(app: AppHandle, path: String, query: String) -> Cmd<usize> {
    blocking(app, move |_| {
        Ok(crate::wellsky::load_people(&path, &query)?.len())
    })
    .await
}

/// Sends a sample memo to Ollama with the given settings.
#[tauri::command]
pub async fn test_ollama(app: AppHandle, settings: Settings) -> Cmd<MemoDraft> {
    blocking(app, move |_| {
        let draft =
            crate::memo::parse_local("Called Sam at 2:15, left voicemail, try Alex next", &[]);
        let filled = crate::ollama::fill(draft, &settings, &[]);
        match filled.warning {
            Some(w) => Err(AppError::Service(w)),
            None => Ok(filled),
        }
    })
    .await
}

#[tauri::command]
pub fn hide_window(app: AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.hide();
    }
}
