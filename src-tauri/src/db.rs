//! tickets.db: the tracker's own database. It never writes to the WellSky
//! database.

use std::path::Path;
use std::sync::{Mutex, MutexGuard};

use chrono::{DateTime, Duration, Utc};
use rusqlite::{params, Connection, OptionalExtension, Row, Transaction};

use crate::error::{AppError, AppResult};
use crate::models::*;
use crate::plan;
use crate::rules::{self, RuleSettings};
use crate::settings::Settings;

const MIGRATIONS: &[&str] = &[
    // 1: first schema.
    r#"
    CREATE TABLE ticket (
        id            INTEGER PRIMARY KEY,
        title         TEXT NOT NULL,
        ticket_type   TEXT NOT NULL,
        client_ref    TEXT,
        client_name   TEXT,
        shift_ref     TEXT,
        shift_start   TEXT,
        status        TEXT NOT NULL,
        waiting_on    TEXT,
        follow_up_at  TEXT,
        priority      INTEGER NOT NULL DEFAULT 0,
        flagged       INTEGER NOT NULL DEFAULT 0,
        opened_at     TEXT NOT NULL,
        closed_at     TEXT,
        outcome_note  TEXT,
        notified_at   TEXT
    );
    CREATE INDEX ticket_status ON ticket(status);

    CREATE TABLE ticket_event (
        id            INTEGER PRIMARY KEY,
        ticket_id     INTEGER NOT NULL REFERENCES ticket(id) ON DELETE CASCADE,
        at            TEXT NOT NULL,
        kind          TEXT NOT NULL,
        contact_ref   TEXT,
        contact_name  TEXT,
        phone         TEXT,
        outcome       TEXT,
        note          TEXT,
        source        TEXT NOT NULL,
        transcript    TEXT
    );
    CREATE INDEX ticket_event_ticket ON ticket_event(ticket_id, at);

    CREATE TABLE ticket_candidate (
        id             INTEGER PRIMARY KEY,
        ticket_id      INTEGER NOT NULL REFERENCES ticket(id) ON DELETE CASCADE,
        caregiver_ref  TEXT,
        caregiver_name TEXT NOT NULL,
        phone          TEXT,
        rank           INTEGER NOT NULL,
        status         TEXT NOT NULL
    );
    CREATE INDEX ticket_candidate_ticket ON ticket_candidate(ticket_id, rank);

    CREATE TABLE next_step (
        id         INTEGER PRIMARY KEY,
        ticket_id  INTEGER NOT NULL REFERENCES ticket(id) ON DELETE CASCADE,
        text       TEXT NOT NULL,
        due_at     TEXT,
        done_at    TEXT,
        made_by    TEXT NOT NULL
    );
    CREATE INDEX next_step_ticket ON next_step(ticket_id);

    CREATE TABLE setting (
        key   TEXT PRIMARY KEY,
        value TEXT NOT NULL
    );
    "#,
    // 2: tickets that caused each other (cascades).
    r#"
    ALTER TABLE ticket ADD COLUMN caused_by INTEGER REFERENCES ticket(id) ON DELETE SET NULL;
    ALTER TABLE ticket ADD COLUMN cause_note TEXT;
    CREATE INDEX ticket_caused_by ON ticket(caused_by);
    "#,
    // 3: each ticket's plan, set out when it opens.
    r#"
    CREATE TABLE plan_step (
        id         INTEGER PRIMARY KEY,
        ticket_id  INTEGER NOT NULL REFERENCES ticket(id) ON DELETE CASCADE,
        position   INTEGER NOT NULL,
        key        TEXT NOT NULL,
        text       TEXT NOT NULL,
        done_at    TEXT,
        skipped    INTEGER NOT NULL DEFAULT 0,
        note       TEXT,
        UNIQUE (ticket_id, key)
    );
    CREATE INDEX plan_step_ticket ON plan_step(ticket_id, position);
    "#,
    // 4: arrows between steps of different cases.
    r#"
    CREATE TABLE plan_link (
        from_step INTEGER NOT NULL REFERENCES plan_step(id) ON DELETE CASCADE,
        to_step   INTEGER NOT NULL REFERENCES plan_step(id) ON DELETE CASCADE,
        PRIMARY KEY (from_step, to_step)
    );
    CREATE INDEX plan_link_to ON plan_link(to_step);
    "#,
];

/// The migration that added plans. Open tickets from before it get one.
const PLANS_ADDED: usize = 3;

/// "today 3 PM", "tomorrow 8:30 AM" or "Mon 9 AM", in the computer's time zone.
pub fn shift_label(at: DateTime<Utc>, now: DateTime<Utc>) -> String {
    use chrono::Local;
    let at = at.with_timezone(&Local);
    let today = now.with_timezone(&Local).date_naive();
    let day = match (at.date_naive() - today).num_days() {
        0 => "today".to_string(),
        1 => "tomorrow".to_string(),
        _ => at.format("%a").to_string(),
    };
    let time = if at.format("%M").to_string() == "00" {
        at.format("%-I %p")
    } else {
        at.format("%-I:%M %p")
    };
    format!("{day} {time}")
}

pub struct Store {
    conn: Mutex<Connection>,
}

const TICKET_COLS: &str =
    "id, title, ticket_type, client_ref, client_name, shift_ref, shift_start, \
     status, waiting_on, follow_up_at, priority, flagged, opened_at, closed_at, outcome_note, \
     caused_by, cause_note";
const EVENT_COLS: &str =
    "id, ticket_id, at, kind, contact_ref, contact_name, phone, outcome, note, source, transcript";
const CANDIDATE_COLS: &str = "id, ticket_id, caregiver_ref, caregiver_name, phone, rank, status";
const STEP_COLS: &str = "id, ticket_id, text, due_at, done_at, made_by";
const PLAN_COLS: &str = "id, ticket_id, position, key, text, done_at, skipped, note";

fn plan_from_row(r: &Row<'_>) -> rusqlite::Result<PlanStep> {
    Ok(PlanStep {
        id: r.get(0)?,
        ticket_id: r.get(1)?,
        position: r.get(2)?,
        key: r.get(3)?,
        text: r.get(4)?,
        done_at: r.get(5)?,
        skipped: r.get(6)?,
        note: r.get(7)?,
    })
}

/// Sets out the plan for a new ticket. A shift left open by a caregiver who
/// moved to another case gets the short plan for that.
fn insert_plan(
    conn: &Connection,
    ticket_id: i64,
    kind: TicketType,
    cascade: bool,
) -> AppResult<()> {
    let stages = if cascade {
        plan::cascade_template()
    } else {
        plan::template(kind)
    };
    for (i, (key, text)) in stages.iter().enumerate() {
        conn.execute(
            "INSERT OR IGNORE INTO plan_step(ticket_id, position, key, text) VALUES (?1, ?2, ?3, ?4)",
            params![ticket_id, i as i64, key, text],
        )?;
    }
    Ok(())
}

fn load_plan(conn: &Connection, ticket_id: i64) -> AppResult<Vec<PlanStep>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {PLAN_COLS} FROM plan_step WHERE ticket_id = ?1 ORDER BY position, id"
    ))?;
    let rows = stmt.query_map(params![ticket_id], plan_from_row)?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// Ticks off a stage by its key, if it's still open. Returns whether it changed.
///
/// Calls you added before it that were never made are skipped, since the
/// stage they were for is done.
fn finish_stage(
    conn: &Connection,
    ticket_id: i64,
    key: &str,
    note: Option<&str>,
    now: DateTime<Utc>,
) -> AppResult<bool> {
    let changed = conn.execute(
        "UPDATE plan_step SET done_at = ?3, note = ?4
          WHERE ticket_id = ?1 AND key = ?2 AND done_at IS NULL AND skipped = 0",
        params![ticket_id, key, now, note],
    )?;
    if changed > 0 {
        let position: i64 = conn.query_row(
            "SELECT position FROM plan_step WHERE ticket_id = ?1 AND key = ?2",
            params![ticket_id, key],
            |r| r.get(0),
        )?;
        skip_before(conn, ticket_id, position, true)?;
    }
    Ok(changed > 0)
}

/// Skips the open steps that come before `position`: only the ones you added
/// when `custom_only`, or all of them.
fn skip_before(
    conn: &Connection,
    ticket_id: i64,
    position: i64,
    custom_only: bool,
) -> AppResult<()> {
    for step in load_plan(conn, ticket_id)? {
        if step.position < position
            && step.is_open()
            && step.key != plan::CLOSE
            && (!custom_only || plan::is_custom(&step.key))
        {
            conn.execute(
                "UPDATE plan_step SET skipped = 1 WHERE id = ?1",
                params![step.id],
            )?;
        }
    }
    Ok(())
}

/// Adds a step of your own to a ticket's plan and returns its id.
///
/// It goes just before the "find cover" stage while that's open, so calls
/// line up ahead of it, and otherwise just before the first open step, so it's
/// what you do next. A finished step is added done, with its note.
fn insert_custom(
    conn: &Connection,
    ticket_id: i64,
    text: &str,
    done: Option<(DateTime<Utc>, Option<&str>)>,
) -> AppResult<i64> {
    let text = text.trim();
    if text.is_empty() {
        return Err(AppError::Invalid("A step needs a few words.".into()));
    }
    let mut plan = load_plan(conn, ticket_id)?;
    let at = plan
        .iter()
        .position(|s| s.key == plan::COVER && s.is_open())
        .or_else(|| plan.iter().position(|s| s.is_open()))
        .unwrap_or(plan.len());
    let next = plan
        .iter()
        .filter_map(|s| s.key.strip_prefix(plan::CUSTOM)?.parse::<i64>().ok())
        .max()
        .unwrap_or(0)
        + 1;
    let (done_at, note) = done.map_or((None, None), |(t, n)| (Some(t), n));
    conn.execute(
        "INSERT INTO plan_step(ticket_id, position, key, text, done_at, note)
         VALUES (?1, -1, ?2, ?3, ?4, ?5)",
        params![
            ticket_id,
            format!("{}{next}", plan::CUSTOM),
            text,
            done_at,
            note
        ],
    )?;
    let id = conn.last_insert_rowid();
    let new = conn.query_row(
        &format!("SELECT {PLAN_COLS} FROM plan_step WHERE id = ?1"),
        params![id],
        plan_from_row,
    )?;
    plan.insert(at, new);
    for (i, step) in plan.iter().enumerate() {
        conn.execute(
            "UPDATE plan_step SET position = ?2 WHERE id = ?1",
            params![step.id, i as i64],
        )?;
    }
    Ok(id)
}

const LINK_SELECT: &str = "SELECT l.from_step, l.to_step, a.ticket_id, b.ticket_id,
            ta.client_name, tb.client_name, a.text, b.text
       FROM plan_link l
       JOIN plan_step a ON a.id = l.from_step
       JOIN plan_step b ON b.id = l.to_step
       JOIN ticket ta ON ta.id = a.ticket_id
       JOIN ticket tb ON tb.id = b.ticket_id";

fn link_from_row(r: &Row<'_>) -> rusqlite::Result<PlanLink> {
    Ok(PlanLink {
        from_step: r.get(0)?,
        to_step: r.get(1)?,
        from_ticket: r.get(2)?,
        to_ticket: r.get(3)?,
        from_client: r.get(4)?,
        to_client: r.get(5)?,
        from_text: r.get(6)?,
        to_text: r.get(7)?,
    })
}

/// The arrows into and out of one ticket's plan.
fn load_links(conn: &Connection, ticket_id: i64) -> AppResult<Vec<PlanLink>> {
    let mut stmt = conn.prepare(&format!(
        "{LINK_SELECT} WHERE a.ticket_id = ?1 OR b.ticket_id = ?1 ORDER BY l.rowid"
    ))?;
    let rows = stmt.query_map(params![ticket_id], link_from_row)?;
    Ok(rows.collect::<Result<_, _>>()?)
}

fn insert_link(conn: &Connection, from_step: i64, to_step: i64) -> AppResult<()> {
    conn.execute(
        "INSERT OR IGNORE INTO plan_link(from_step, to_step) VALUES (?1, ?2)",
        params![from_step, to_step],
    )?;
    Ok(())
}

/// Gives open tickets from before plans existed a plan of their own, with the
/// cover already found where the log shows it.
fn backfill_plans(conn: &Connection, now: DateTime<Utc>) -> AppResult<()> {
    let mut stmt = conn.prepare(
        "SELECT id, ticket_type, caused_by IS NOT NULL FROM ticket
          WHERE status NOT IN ('resolved', 'cancelled')",
    )?;
    let open: Vec<(i64, TicketType, bool)> = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<Result<_, _>>()?;
    for (id, kind, cascade) in open {
        insert_plan(conn, id, kind, cascade)?;
        let covered: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM ticket_candidate WHERE ticket_id = ?1 AND status = 'accepted')
                 OR EXISTS(SELECT 1 FROM ticket_event WHERE ticket_id = ?1
                            AND (kind = 'shift_change' OR outcome = 'reached_yes'))",
            params![id],
            |r| r.get(0),
        )?;
        if covered {
            finish_stage(conn, id, plan::COVER, Some("Covered before plans"), now)?;
        }
    }
    Ok(())
}

fn load_related(conn: &Connection, id: i64) -> AppResult<Vec<Ticket>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {TICKET_COLS} FROM ticket
          WHERE id = (SELECT caused_by FROM ticket WHERE id = ?1) OR caused_by = ?1
          ORDER BY opened_at, id"
    ))?;
    let rows = stmt.query_map(params![id], ticket_from_row)?;
    Ok(rows.collect::<Result<_, _>>()?)
}

fn ticket_from_row(r: &Row<'_>) -> rusqlite::Result<Ticket> {
    Ok(Ticket {
        id: r.get(0)?,
        title: r.get(1)?,
        ticket_type: r.get(2)?,
        client_ref: r.get(3)?,
        client_name: r.get(4)?,
        shift_ref: r.get(5)?,
        shift_start: r.get(6)?,
        status: r.get(7)?,
        waiting_on: r.get(8)?,
        follow_up_at: r.get(9)?,
        priority: r.get(10)?,
        flagged: r.get(11)?,
        opened_at: r.get(12)?,
        closed_at: r.get(13)?,
        outcome_note: r.get(14)?,
        caused_by: r.get(15)?,
        cause_note: r.get(16)?,
    })
}

fn event_from_row(r: &Row<'_>) -> rusqlite::Result<TicketEvent> {
    Ok(TicketEvent {
        id: r.get(0)?,
        ticket_id: r.get(1)?,
        at: r.get(2)?,
        kind: r.get(3)?,
        contact_ref: r.get(4)?,
        contact_name: r.get(5)?,
        phone: r.get(6)?,
        outcome: r.get(7)?,
        note: r.get(8)?,
        source: r.get(9)?,
        transcript: r.get(10)?,
    })
}

fn candidate_from_row(r: &Row<'_>) -> rusqlite::Result<Candidate> {
    Ok(Candidate {
        id: r.get(0)?,
        ticket_id: r.get(1)?,
        caregiver_ref: r.get(2)?,
        caregiver_name: r.get(3)?,
        phone: r.get(4)?,
        rank: r.get(5)?,
        status: r.get(6)?,
    })
}

fn step_from_row(r: &Row<'_>) -> rusqlite::Result<NextStep> {
    Ok(NextStep {
        id: r.get(0)?,
        ticket_id: r.get(1)?,
        text: r.get(2)?,
        due_at: r.get(3)?,
        done_at: r.get(4)?,
        made_by: r.get(5)?,
    })
}

fn clean(text: Option<String>) -> Option<String> {
    text.map(|t| t.trim().to_owned()).filter(|t| !t.is_empty())
}

impl Store {
    /// Opens (or creates) tickets.db. With the `sqlcipher` feature, `key`
    /// encrypts the file.
    pub fn open(path: &Path, key: Option<&str>) -> AppResult<Store> {
        let conn = Connection::open(path)?;
        Self::init(conn, key)
    }

    pub fn open_in_memory() -> AppResult<Store> {
        Self::init(Connection::open_in_memory()?, None)
    }

    fn init(conn: Connection, key: Option<&str>) -> AppResult<Store> {
        if let Some(key) = key {
            if cfg!(feature = "sqlcipher") {
                conn.pragma_update(None, "key", key)?;
            }
        }
        conn.pragma_update(None, "foreign_keys", true)?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        let store = Store {
            conn: Mutex::new(conn),
        };
        store.migrate()?;
        Ok(store)
    }

    fn conn(&self) -> MutexGuard<'_, Connection> {
        // A panic while holding the lock leaves the data itself intact, so
        // carry on with the inner value.
        self.conn.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn migrate(&self) -> AppResult<()> {
        let mut conn = self.conn();
        let version: usize = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
        let tx = conn.transaction()?;
        for (i, sql) in MIGRATIONS.iter().enumerate().skip(version) {
            tx.execute_batch(sql)?;
            tx.pragma_update(None, "user_version", i + 1)?;
        }
        if (1..PLANS_ADDED).contains(&version) {
            backfill_plans(&tx, Utc::now())?;
        }
        tx.commit()?;
        Ok(())
    }

    // ---------- settings ----------

    pub fn settings(&self) -> AppResult<Settings> {
        let conn = self.conn();
        let raw: Option<String> = conn
            .query_row("SELECT value FROM setting WHERE key = 'app'", [], |r| {
                r.get(0)
            })
            .optional()?;
        Ok(match raw {
            Some(json) => Settings::from_saved(&json),
            None => Settings::default(),
        })
    }

    pub fn save_settings(&self, settings: &Settings) -> AppResult<()> {
        settings.validate().map_err(AppError::Invalid)?;
        let conn = self.conn();
        let previous: Option<String> = conn
            .query_row("SELECT value FROM setting WHERE key = 'app'", [], |r| {
                r.get(0)
            })
            .optional()?;
        let json = settings.to_saved(previous.as_deref())?;
        conn.execute(
            "INSERT INTO setting(key, value) VALUES('app', ?1)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![json],
        )?;
        Ok(())
    }

    // ---------- tickets ----------

    pub fn create_ticket(&self, new: &NewTicket, now: DateTime<Utc>) -> AppResult<Ticket> {
        let title = new.title.trim();
        if title.is_empty() {
            return Err(AppError::Invalid("A ticket needs a title.".into()));
        }
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        if let Some(parent) = new.caused_by {
            load_ticket(&tx, parent)?;
        }
        tx.execute(
            "INSERT INTO ticket(title, ticket_type, client_ref, client_name, shift_ref, shift_start,
                                status, priority, flagged, opened_at, caused_by, cause_note)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 0, ?9, ?10, ?11)",
            params![
                title,
                new.ticket_type,
                clean(new.client_ref.clone()),
                clean(new.client_name.clone()),
                clean(new.shift_ref.clone()),
                new.shift_start,
                Status::Open,
                new.priority,
                now,
                new.caused_by,
                clean(new.cause_note.clone()),
            ],
        )?;
        let id = tx.last_insert_rowid();
        for c in &new.candidates {
            insert_candidate(&tx, id, c)?;
        }
        insert_plan(&tx, id, new.ticket_type, new.caused_by.is_some())?;
        let ticket = load_ticket(&tx, id)?;
        tx.commit()?;
        Ok(ticket)
    }

    pub fn ticket(&self, id: i64) -> AppResult<Ticket> {
        load_ticket(&self.conn(), id)
    }

    pub fn detail(&self, id: i64) -> AppResult<TicketDetail> {
        let conn = self.conn();
        let ticket = load_ticket(&conn, id)?;
        let mut events = load_events(&conn, id)?;
        events.reverse(); // newest first for display
        Ok(TicketDetail {
            ticket,
            events,
            candidates: load_candidates(&conn, id)?,
            steps: load_steps(&conn, id)?,
            related: load_related(&conn, id)?,
            plan: load_plan(&conn, id)?,
            links: load_links(&conn, id)?,
        })
    }

    /// Every ticket that isn't resolved or cancelled.
    pub fn active_tickets(&self) -> AppResult<Vec<Ticket>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(&format!(
            "SELECT {TICKET_COLS} FROM ticket WHERE status NOT IN ('resolved', 'cancelled') ORDER BY id"
        ))?;
        let rows = stmt.query_map([], ticket_from_row)?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn closed_since(&self, since: DateTime<Utc>) -> AppResult<Vec<Ticket>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(&format!(
            "SELECT {TICKET_COLS} FROM ticket WHERE closed_at >= ?1 ORDER BY closed_at DESC"
        ))?;
        let rows = stmt.query_map(params![since], ticket_from_row)?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn fork(
        &self,
        parent_id: i64,
        fork: &Fork,
        now: DateTime<Utc>,
        rules_settings: &RuleSettings,
    ) -> AppResult<Ticket> {
        let caregiver = fork.caregiver_name.trim();
        let from_client = fork.from_client_name.trim();
        if caregiver.is_empty() || from_client.is_empty() {
            return Err(AppError::Invalid(
                "Say which caregiver moves and which client they come from.".into(),
            ));
        }
        let parent = self.ticket(parent_id)?;
        if parent.status.is_closed() {
            return Err(AppError::Invalid("That ticket is closed.".into()));
        }
        if parent
            .client_name
            .as_deref()
            .is_some_and(|c| c.eq_ignore_ascii_case(from_client))
        {
            return Err(AppError::Invalid(
                "The caregiver has to come from a different client.".into(),
            ));
        }
        let when = fork
            .shift_start
            .map(|s| format!(" {}", shift_label(s, now)))
            .unwrap_or_default();
        let cover_note = format!("{caregiver} moves over from {from_client}'s shift");
        let note = match fork
            .note
            .as_deref()
            .map(str::trim)
            .filter(|n| !n.is_empty())
        {
            Some(extra) => format!("{cover_note}. {extra}"),
            None => cover_note,
        };
        let child = self.create_ticket(
            &NewTicket {
                title: format!("Open shift:{when}, {from_client}"),
                ticket_type: TicketType::CallOff,
                client_ref: fork.from_client_ref.clone(),
                client_name: Some(from_client.to_string()),
                shift_ref: fork.shift_ref.clone(),
                shift_start: fork.shift_start,
                priority: parent.priority,
                candidates: vec![],
                caused_by: Some(parent_id),
                cause_note: Some(format!(
                    "{caregiver} moved to cover {}",
                    parent.client_name.as_deref().unwrap_or(&parent.title)
                )),
            },
            now,
        )?;
        {
            let mut conn = self.conn();
            let tx = conn.transaction()?;
            // Mark the caregiver as the one who took it, if they were on the list.
            tx.execute(
                "UPDATE ticket_candidate SET status = 'accepted'
              WHERE ticket_id = ?1 AND lower(caregiver_name) = lower(?2)",
                params![parent_id, caregiver],
            )?;
            // The step in this case where they said yes, or a new one saying so,
            // gets an arrow to the open shift they left behind.
            let moved = match fork
                .note
                .as_deref()
                .map(str::trim)
                .filter(|n| !n.is_empty())
            {
                Some(n) => format!("From {from_client}: {n}"),
                None => format!("Moving over from {from_client}"),
            };
            let ask = match load_plan(&tx, parent_id)?
                .into_iter()
                .find(|s| plan::is_custom(&s.key) && s.is_open() && plan::names(&s.text, caregiver))
            {
                Some(step) => {
                    tx.execute(
                        "UPDATE plan_step SET done_at = ?2, note = ?3 WHERE id = ?1",
                        params![step.id, now, moved],
                    )?;
                    step.id
                }
                None => insert_custom(
                    &tx,
                    parent_id,
                    &format!("Ask {caregiver} from {from_client}"),
                    Some((now, Some(&moved))),
                )?,
            };
            if let Some(first) = load_plan(&tx, child.id)?.first() {
                insert_link(&tx, ask, first.id)?;
            }
            tx.commit()?;
        }
        self.log_event(
            &NewEvent {
                ticket_id: parent_id,
                at: Some(now),
                kind: EventKind::ShiftChange,
                contact_ref: fork.caregiver_ref.clone(),
                contact_name: Some(caregiver.to_string()),
                phone: None,
                outcome: None,
                note: Some(note),
                source: EventSource::Manual,
                transcript: None,
                follow_up_at: None,
                next_step: Some(format!("Fill {from_client}'s shift (new ticket)")),
            },
            now,
            rules_settings,
        )?;
        Ok(child)
    }

    pub fn candidates_for_active(&self) -> AppResult<Vec<Candidate>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(&format!(
            "SELECT {} FROM ticket_candidate c JOIN ticket t ON t.id = c.ticket_id
             WHERE t.status NOT IN ('resolved', 'cancelled')",
            CANDIDATE_COLS
                .split(", ")
                .map(|c| format!("c.{c}"))
                .collect::<Vec<_>>()
                .join(", ")
        ))?;
        let rows = stmt.query_map([], candidate_from_row)?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn board(&self, now: DateTime<Utc>) -> AppResult<Board> {
        let tickets = self.active_tickets()?;
        let conn = self.conn();
        let mut board = Board::default();
        for ticket in tickets {
            let last_event = conn
                .query_row(
                    &format!(
                        "SELECT {EVENT_COLS} FROM ticket_event WHERE ticket_id = ?1
                         ORDER BY at DESC, id DESC LIMIT 1"
                    ),
                    params![ticket.id],
                    event_from_row,
                )
                .optional()?;
            let next_step = conn
                .query_row(
                    &format!(
                        "SELECT {STEP_COLS} FROM next_step WHERE ticket_id = ?1 AND done_at IS NULL
                         ORDER BY due_at IS NULL, due_at, id LIMIT 1"
                    ),
                    params![ticket.id],
                    step_from_row,
                )
                .optional()?;
            let column = column_for(&ticket, now);
            let card = BoardCard {
                ticket,
                column,
                last_event,
                next_step,
            };
            match column {
                Column::Overdue => board.overdue.push(card),
                Column::Ready => board.ready.push(card),
                Column::Blocked => board.blocked.push(card),
                Column::Working => board.working.push(card),
            }
        }
        for col in [
            &mut board.overdue,
            &mut board.ready,
            &mut board.blocked,
            &mut board.working,
        ] {
            col.sort_by_key(|c| card_order(&c.ticket));
        }
        Ok(board)
    }

    pub fn update_ticket(&self, ticket: &Ticket) -> AppResult<Ticket> {
        if ticket.title.trim().is_empty() {
            return Err(AppError::Invalid("A ticket needs a title.".into()));
        }
        let conn = self.conn();
        let changed = conn.execute(
            "UPDATE ticket SET title = ?2, ticket_type = ?3, client_ref = ?4, client_name = ?5,
                    shift_ref = ?6, shift_start = ?7, priority = ?8, follow_up_at = ?9
             WHERE id = ?1",
            params![
                ticket.id,
                ticket.title.trim(),
                ticket.ticket_type,
                clean(ticket.client_ref.clone()),
                clean(ticket.client_name.clone()),
                clean(ticket.shift_ref.clone()),
                ticket.shift_start,
                ticket.priority,
                ticket.follow_up_at,
            ],
        )?;
        if changed == 0 {
            return Err(AppError::NotFound("ticket"));
        }
        load_ticket(&conn, ticket.id)
    }

    /// Resolves, cancels or reopens a ticket.
    pub fn set_status(
        &self,
        id: i64,
        status: Status,
        note: Option<String>,
        now: DateTime<Utc>,
    ) -> AppResult<Ticket> {
        let conn = self.conn();
        let closed_at = status.is_closed().then_some(now);
        let changed = if status.is_closed() {
            conn.execute(
                "UPDATE ticket SET status = ?2, closed_at = ?3, outcome_note = ?4,
                        follow_up_at = NULL, waiting_on = NULL, flagged = 0
                 WHERE id = ?1",
                params![id, status, closed_at, clean(note)],
            )?
        } else {
            conn.execute(
                "UPDATE ticket SET status = ?2, closed_at = NULL WHERE id = ?1",
                params![id, status],
            )?
        };
        if changed == 0 {
            return Err(AppError::NotFound("ticket"));
        }
        if status == Status::Resolved {
            finish_stage(&conn, id, plan::CLOSE, None, now)?;
        }
        load_ticket(&conn, id)
    }

    /// Pushes the follow-up out by `minutes` and marks the ticket blocked.
    pub fn snooze(&self, id: i64, minutes: i64, now: DateTime<Utc>) -> AppResult<Ticket> {
        if !(1..=7 * 24 * 60).contains(&minutes) {
            return Err(AppError::Invalid(
                "Snooze must be between 1 minute and 7 days.".into(),
            ));
        }
        let conn = self.conn();
        let ticket = load_ticket(&conn, id)?;
        if ticket.status.is_closed() {
            return Err(AppError::Invalid("This ticket is closed.".into()));
        }
        conn.execute(
            "UPDATE ticket SET status = 'blocked', follow_up_at = ?2 WHERE id = ?1",
            params![id, now + Duration::minutes(minutes)],
        )?;
        load_ticket(&conn, id)
    }

    // ---------- activity log ----------

    /// Adds an entry to a ticket's log and lets the rules set its state.
    pub fn log_event(
        &self,
        event: &NewEvent,
        now: DateTime<Utc>,
        rules_settings: &RuleSettings,
    ) -> AppResult<TicketDetail> {
        {
            let mut conn = self.conn();
            let tx = conn.transaction()?;
            let ticket = load_ticket(&tx, event.ticket_id)?;
            let candidates = load_candidates(&tx, ticket.id)?;
            let prior = load_events(&tx, ticket.id)?;
            let at = event.at.unwrap_or(now);

            tx.execute(
                "INSERT INTO ticket_event(ticket_id, at, kind, contact_ref, contact_name, phone,
                                          outcome, note, source, transcript)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                params![
                    ticket.id,
                    at,
                    event.kind,
                    clean(event.contact_ref.clone()),
                    clean(event.contact_name.clone()),
                    clean(event.phone.clone()),
                    event.outcome,
                    clean(event.note.clone()),
                    event.source,
                    clean(event.transcript.clone()),
                ],
            )?;

            let out = rules::apply(&ticket, &candidates, &prior, event, now, rules_settings);
            tx.execute(
                "UPDATE ticket SET status = ?2, waiting_on = ?3, follow_up_at = ?4, flagged = ?5
                 WHERE id = ?1",
                params![
                    ticket.id,
                    out.status,
                    out.waiting_on,
                    out.follow_up_at,
                    out.flagged
                ],
            )?;
            for (cand_id, status) in &out.candidate_updates {
                tx.execute(
                    "UPDATE ticket_candidate SET status = ?2 WHERE id = ?1 AND ticket_id = ?3",
                    params![cand_id, status, ticket.id],
                )?;
            }
            if out.replace_rule_steps {
                tx.execute(
                    "UPDATE next_step SET done_at = ?2
                     WHERE ticket_id = ?1 AND made_by = 'rule' AND done_at IS NULL",
                    params![ticket.id, now],
                )?;
            }
            for step in &out.steps {
                tx.execute(
                    "INSERT INTO next_step(ticket_id, text, due_at, made_by) VALUES (?1, ?2, ?3, 'rule')",
                    params![ticket.id, step.text, step.due_at],
                )?;
            }
            if !ticket.status.is_closed() {
                // A call settles the step you added for that person, if any.
                if let (Some((done, note)), Some(who)) =
                    (plan::call_result(event), event.contact_name.as_deref())
                {
                    if let Some(step) = load_plan(&tx, ticket.id)?.into_iter().find(|s| {
                        s.is_open() && plan::is_custom(&s.key) && plan::names(&s.text, who)
                    }) {
                        tx.execute(
                            "UPDATE plan_step SET done_at = ?2, note = ?3 WHERE id = ?1",
                            params![step.id, done.then_some(at), note],
                        )?;
                    }
                }
                for (key, note) in plan::finished_by(ticket.ticket_type, event) {
                    finish_stage(&tx, ticket.id, key, Some(&note), at)?;
                }
            }
            tx.commit()?;
        }
        self.detail(event.ticket_id)
    }

    pub fn update_event_note(&self, event_id: i64, note: Option<String>) -> AppResult<()> {
        let changed = self.conn().execute(
            "UPDATE ticket_event SET note = ?2 WHERE id = ?1",
            params![event_id, clean(note)],
        )?;
        if changed == 0 {
            return Err(AppError::NotFound("log entry"));
        }
        Ok(())
    }

    // ---------- next steps ----------

    pub fn add_step(
        &self,
        ticket_id: i64,
        text: &str,
        due_at: Option<DateTime<Utc>>,
        made_by: StepMaker,
    ) -> AppResult<NextStep> {
        let text = text.trim();
        if text.is_empty() {
            return Err(AppError::Invalid("A step needs some text.".into()));
        }
        let conn = self.conn();
        load_ticket(&conn, ticket_id)?;
        conn.execute(
            "INSERT INTO next_step(ticket_id, text, due_at, made_by) VALUES (?1, ?2, ?3, ?4)",
            params![ticket_id, text, due_at, made_by],
        )?;
        let id = conn.last_insert_rowid();
        Ok(conn.query_row(
            &format!("SELECT {STEP_COLS} FROM next_step WHERE id = ?1"),
            params![id],
            step_from_row,
        )?)
    }

    pub fn set_step_done(&self, step_id: i64, done: bool, now: DateTime<Utc>) -> AppResult<()> {
        let conn = self.conn();
        let changed = conn.execute(
            "UPDATE next_step SET done_at = ?2 WHERE id = ?1",
            params![step_id, done.then_some(now)],
        )?;
        if changed == 0 {
            return Err(AppError::NotFound("step"));
        }
        if done {
            // A step that means the same as a plan stage ticks the stage too.
            let (ticket_id, text): (i64, String) = conn.query_row(
                "SELECT ticket_id, text FROM next_step WHERE id = ?1",
                params![step_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            if let Some(key) = plan::key_for_step(&text) {
                if key != plan::CLOSE {
                    finish_stage(&conn, ticket_id, key, None, now)?;
                }
            }
        }
        Ok(())
    }

    // ---------- plans ----------

    /// Marks a plan step done, skipped or open again, or jumps ahead to it.
    ///
    /// Marking it done also ticks any open next step that means the same thing,
    /// and skips calls you added before it that were never made. Jumping to a
    /// step skips every open step before it. The last stage, closing the
    /// ticket, is done by resolving the ticket. Notes stay as they were.
    pub fn set_plan_step(
        &self,
        step_id: i64,
        mark: PlanMark,
        now: DateTime<Utc>,
    ) -> AppResult<TicketDetail> {
        let ticket_id = {
            let mut conn = self.conn();
            let tx = conn.transaction()?;
            let step = tx
                .query_row(
                    &format!("SELECT {PLAN_COLS} FROM plan_step WHERE id = ?1"),
                    params![step_id],
                    plan_from_row,
                )
                .optional()?
                .ok_or(AppError::NotFound("plan step"))?;
            let ticket = load_ticket(&tx, step.ticket_id)?;
            if ticket.status.is_closed() {
                return Err(AppError::Invalid("This ticket is closed.".into()));
            }
            if step.key == plan::CLOSE && mark == PlanMark::Done {
                return Err(AppError::Invalid(
                    "Resolve the ticket to finish its last step.".into(),
                ));
            }
            match mark {
                PlanMark::Done => {
                    tx.execute(
                        "UPDATE plan_step SET done_at = ?2, skipped = 0 WHERE id = ?1",
                        params![step_id, now],
                    )?;
                    skip_before(&tx, ticket.id, step.position, true)?;
                    let open: Vec<(i64, String)> = tx
                        .prepare(
                            "SELECT id, text FROM next_step WHERE ticket_id = ?1 AND done_at IS NULL",
                        )?
                        .query_map(params![ticket.id], |r| Ok((r.get(0)?, r.get(1)?)))?
                        .collect::<Result<_, _>>()?;
                    for (id, text) in open {
                        if plan::key_for_step(&text) == Some(step.key.as_str()) {
                            tx.execute(
                                "UPDATE next_step SET done_at = ?2 WHERE id = ?1",
                                params![id, now],
                            )?;
                        }
                    }
                }
                PlanMark::Skipped => {
                    tx.execute(
                        "UPDATE plan_step SET done_at = NULL, skipped = 1 WHERE id = ?1",
                        params![step_id],
                    )?;
                }
                PlanMark::Open => {
                    tx.execute(
                        "UPDATE plan_step SET done_at = NULL, skipped = 0 WHERE id = ?1",
                        params![step_id],
                    )?;
                }
                PlanMark::Jump => {
                    tx.execute(
                        "UPDATE plan_step SET done_at = NULL, skipped = 0 WHERE id = ?1",
                        params![step_id],
                    )?;
                    skip_before(&tx, ticket.id, step.position, false)?;
                }
            }
            tx.commit()?;
            ticket.id
        };
        self.detail(ticket_id)
    }

    /// Adds a step of your own to an open ticket's plan, such as the next
    /// caregiver to call.
    pub fn add_plan_step(&self, ticket_id: i64, text: &str) -> AppResult<TicketDetail> {
        {
            let mut conn = self.conn();
            let tx = conn.transaction()?;
            let ticket = load_ticket(&tx, ticket_id)?;
            if ticket.status.is_closed() {
                return Err(AppError::Invalid("This ticket is closed.".into()));
            }
            insert_custom(&tx, ticket_id, text, None)?;
            tx.commit()?;
        }
        self.detail(ticket_id)
    }

    /// Offers a caregiver who just freed up in this case to other open cases.
    ///
    /// This case gets a done step saying so, and each of the others gets a
    /// step to ask them, with an arrow from one to the other.
    pub fn offer(
        &self,
        ticket_id: i64,
        offer: &Offer,
        now: DateTime<Utc>,
    ) -> AppResult<TicketDetail> {
        let caregiver = offer.caregiver_name.trim();
        if caregiver.is_empty() {
            return Err(AppError::Invalid("Say which caregiver is free.".into()));
        }
        let mut targets = offer.to_tickets.clone();
        targets.sort_unstable();
        targets.dedup();
        targets.retain(|t| *t != ticket_id);
        if targets.is_empty() {
            return Err(AppError::Invalid(
                "Pick at least one other case to offer them to.".into(),
            ));
        }
        {
            let mut conn = self.conn();
            let tx = conn.transaction()?;
            let ticket = load_ticket(&tx, ticket_id)?;
            if ticket.status.is_closed() {
                return Err(AppError::Invalid("This ticket is closed.".into()));
            }
            let mut asks = Vec::with_capacity(targets.len());
            for target in &targets {
                let other = load_ticket(&tx, *target)?;
                if other.status.is_closed() {
                    return Err(AppError::Invalid(format!("{} is closed.", other.title)));
                }
                asks.push(insert_custom(
                    &tx,
                    other.id,
                    &format!("Ask {caregiver} to take a shift"),
                    None,
                )?);
            }
            let cases = if asks.len() == 1 { "case" } else { "cases" };
            let note = format!("Asking about {} other {cases}", asks.len());
            let from = insert_custom(
                &tx,
                ticket_id,
                &format!("Offer {caregiver} other shifts"),
                Some((now, Some(&note))),
            )?;
            for to in asks {
                insert_link(&tx, from, to)?;
            }
            tx.commit()?;
        }
        self.detail(ticket_id)
    }

    /// Every open ticket with its plan and what to do now, most pressing first,
    /// and the arrows between their plans.
    pub fn plans(&self, now: DateTime<Utc>) -> AppResult<PlanBoard> {
        let tickets = self.active_tickets()?;
        let conn = self.conn();
        let mut lanes = Vec::with_capacity(tickets.len());
        for ticket in tickets {
            let last_event = conn
                .query_row(
                    &format!(
                        "SELECT {EVENT_COLS} FROM ticket_event WHERE ticket_id = ?1
                         ORDER BY at DESC, id DESC LIMIT 1"
                    ),
                    params![ticket.id],
                    event_from_row,
                )
                .optional()?;
            let plan = load_plan(&conn, ticket.id)?;
            // Steps that only repeat a stage of the plan stay out of the way.
            let actions = load_steps(&conn, ticket.id)?
                .into_iter()
                .filter(|s| s.done_at.is_none())
                .filter(|s| {
                    !plan::key_for_step(&s.text).is_some_and(|k| plan.iter().any(|p| p.key == k))
                })
                .collect();
            lanes.push(PlanLane {
                column: column_for(&ticket, now),
                plan,
                ticket,
                actions,
                last_event,
            });
        }
        lanes.sort_by_key(|l| (column_rank(l.column), card_order(&l.ticket)));
        let mut stmt = conn.prepare(&format!(
            "{LINK_SELECT}
              WHERE ta.status NOT IN ('resolved', 'cancelled')
                AND tb.status NOT IN ('resolved', 'cancelled')
              ORDER BY l.rowid"
        ))?;
        let links = stmt
            .query_map([], link_from_row)?
            .collect::<Result<_, _>>()?;
        Ok(PlanBoard { lanes, links })
    }

    // ---------- candidates ----------

    pub fn add_candidate(&self, ticket_id: i64, new: &NewCandidate) -> AppResult<Candidate> {
        if new.caregiver_name.trim().is_empty() {
            return Err(AppError::Invalid("A caregiver needs a name.".into()));
        }
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        load_ticket(&tx, ticket_id)?;
        let id = insert_candidate(&tx, ticket_id, new)?;
        let cand = tx.query_row(
            &format!("SELECT {CANDIDATE_COLS} FROM ticket_candidate WHERE id = ?1"),
            params![id],
            candidate_from_row,
        )?;
        tx.commit()?;
        Ok(cand)
    }

    pub fn set_candidate_status(&self, cand_id: i64, status: CandidateStatus) -> AppResult<()> {
        let changed = self.conn().execute(
            "UPDATE ticket_candidate SET status = ?2 WHERE id = ?1",
            params![cand_id, status],
        )?;
        if changed == 0 {
            return Err(AppError::NotFound("caregiver"));
        }
        Ok(())
    }

    pub fn remove_candidate(&self, cand_id: i64) -> AppResult<()> {
        self.conn().execute(
            "DELETE FROM ticket_candidate WHERE id = ?1",
            params![cand_id],
        )?;
        Ok(())
    }

    // ---------- housekeeping ----------

    /// Clears transcripts older than `days`. The log entries stay.
    pub fn purge_transcripts(&self, now: DateTime<Utc>, days: i64) -> AppResult<usize> {
        let cutoff = now - Duration::days(days);
        Ok(self.conn().execute(
            "UPDATE ticket_event SET transcript = NULL WHERE transcript IS NOT NULL AND at < ?1",
            params![cutoff],
        )?)
    }

    /// Tickets whose follow-up time has passed and that haven't had a
    /// reminder for that time yet. Marks them as reminded.
    pub fn take_due_reminders(&self, now: DateTime<Utc>) -> AppResult<Vec<Ticket>> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let due: Vec<Ticket> = {
            let mut stmt = tx.prepare(&format!(
                "SELECT {TICKET_COLS} FROM ticket
                 WHERE status NOT IN ('resolved', 'cancelled')
                   AND follow_up_at IS NOT NULL AND follow_up_at <= ?1
                   AND (notified_at IS NULL OR notified_at < follow_up_at)"
            ))?;
            let rows = stmt.query_map(params![now], ticket_from_row)?;
            rows.collect::<Result<_, _>>()?
        };
        for t in &due {
            tx.execute(
                "UPDATE ticket SET notified_at = ?2 WHERE id = ?1",
                params![t.id, now],
            )?;
        }
        tx.commit()?;
        Ok(due)
    }
}

fn insert_candidate(tx: &Transaction<'_>, ticket_id: i64, c: &NewCandidate) -> AppResult<i64> {
    let rank: i32 = tx.query_row(
        "SELECT COALESCE(MAX(rank), 0) + 1 FROM ticket_candidate WHERE ticket_id = ?1",
        params![ticket_id],
        |r| r.get(0),
    )?;
    tx.execute(
        "INSERT INTO ticket_candidate(ticket_id, caregiver_ref, caregiver_name, phone, rank, status)
         VALUES (?1, ?2, ?3, ?4, ?5, 'untried')",
        params![
            ticket_id,
            clean(c.caregiver_ref.clone()),
            c.caregiver_name.trim(),
            clean(c.phone.clone()),
            rank
        ],
    )?;
    Ok(tx.last_insert_rowid())
}

fn load_ticket(conn: &Connection, id: i64) -> AppResult<Ticket> {
    conn.query_row(
        &format!("SELECT {TICKET_COLS} FROM ticket WHERE id = ?1"),
        params![id],
        ticket_from_row,
    )
    .optional()?
    .ok_or(AppError::NotFound("ticket"))
}

fn load_events(conn: &Connection, ticket_id: i64) -> AppResult<Vec<TicketEvent>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {EVENT_COLS} FROM ticket_event WHERE ticket_id = ?1 ORDER BY at, id"
    ))?;
    let rows = stmt.query_map(params![ticket_id], event_from_row)?;
    Ok(rows.collect::<Result<_, _>>()?)
}

fn load_candidates(conn: &Connection, ticket_id: i64) -> AppResult<Vec<Candidate>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {CANDIDATE_COLS} FROM ticket_candidate WHERE ticket_id = ?1 ORDER BY rank, id"
    ))?;
    let rows = stmt.query_map(params![ticket_id], candidate_from_row)?;
    Ok(rows.collect::<Result<_, _>>()?)
}

fn load_steps(conn: &Connection, ticket_id: i64) -> AppResult<Vec<NextStep>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {STEP_COLS} FROM next_step WHERE ticket_id = ?1
         ORDER BY done_at IS NOT NULL, due_at IS NULL, due_at, id"
    ))?;
    let rows = stmt.query_map(params![ticket_id], step_from_row)?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// The order columns show in, most pressing first.
fn column_rank(column: Column) -> u8 {
    match column {
        Column::Overdue => 0,
        Column::Ready => 1,
        Column::Working => 2,
        Column::Blocked => 3,
    }
}

/// Which board column a ticket belongs in.
pub fn column_for(ticket: &Ticket, now: DateTime<Utc>) -> Column {
    if ticket.follow_up_at.is_some_and(|f| f <= now) {
        return Column::Overdue;
    }
    match ticket.status {
        Status::Blocked => Column::Blocked,
        Status::Working => Column::Working,
        _ => Column::Ready,
    }
}

/// Flagged first, then by follow-up time, then shift start, then age.
fn card_order(t: &Ticket) -> (bool, i32, i64, i64, i64) {
    (
        !t.flagged,
        -t.priority,
        t.follow_up_at.map_or(i64::MAX, |d| d.timestamp()),
        t.shift_start.map_or(i64::MAX, |d| d.timestamp()),
        t.id,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn now() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 16, 20, 0, 0).unwrap()
    }

    fn new_ticket(title: &str, cands: &[&str]) -> NewTicket {
        NewTicket {
            title: title.into(),
            ticket_type: TicketType::CallOff,
            client_ref: Some("C1".into()),
            client_name: Some("Ruth Alder".into()),
            shift_ref: None,
            shift_start: Some(now() + Duration::hours(20)),
            priority: 0,
            candidates: cands
                .iter()
                .map(|n| NewCandidate {
                    caregiver_ref: None,
                    caregiver_name: (*n).into(),
                    phone: None,
                })
                .collect(),
            caused_by: None,
            cause_note: None,
        }
    }

    fn fork_from(client: &str, caregiver: &str) -> Fork {
        Fork {
            caregiver_name: caregiver.into(),
            caregiver_ref: None,
            from_client_name: client.into(),
            from_client_ref: None,
            shift_start: Some(now() + Duration::hours(2)),
            shift_ref: None,
            note: None,
        }
    }

    fn call(ticket_id: i64, who: &str, outcome: Outcome) -> NewEvent {
        NewEvent {
            ticket_id,
            at: None,
            kind: EventKind::CallOut,
            contact_ref: None,
            contact_name: Some(who.into()),
            phone: None,
            outcome: Some(outcome),
            note: None,
            source: EventSource::Manual,
            transcript: Some("called and left a voicemail".into()),
            follow_up_at: None,
            next_step: None,
        }
    }

    #[test]
    fn create_and_load_ticket_with_candidates() {
        let store = Store::open_in_memory().unwrap();
        let t = store
            .create_ticket(
                &new_ticket("Call-off", &["Dana Pruitt", "Omar Fields"]),
                now(),
            )
            .unwrap();
        assert_eq!(t.status, Status::Open);
        let d = store.detail(t.id).unwrap();
        assert_eq!(d.candidates.len(), 2);
        assert_eq!(d.candidates[1].rank, 2);
        assert!(store.create_ticket(&new_ticket("  ", &[]), now()).is_err());
    }

    #[test]
    fn logging_a_voicemail_runs_the_rules() {
        let store = Store::open_in_memory().unwrap();
        let t = store
            .create_ticket(
                &new_ticket("Call-off", &["Dana Pruitt", "Omar Fields"]),
                now(),
            )
            .unwrap();
        let d = store
            .log_event(
                &call(t.id, "Dana Pruitt", Outcome::Voicemail),
                now(),
                &RuleSettings::default(),
            )
            .unwrap();
        assert_eq!(d.ticket.status, Status::Blocked);
        assert_eq!(d.events.len(), 1);
        assert_eq!(d.candidates[0].status, CandidateStatus::Trying);
        let open: Vec<_> = d.steps.iter().filter(|s| s.done_at.is_none()).collect();
        assert_eq!(open.len(), 2);

        // A decline replaces the rule-made steps.
        let d = store
            .log_event(
                &call(t.id, "Dana Pruitt", Outcome::ReachedNo),
                now(),
                &RuleSettings::default(),
            )
            .unwrap();
        let open: Vec<_> = d.steps.iter().filter(|s| s.done_at.is_none()).collect();
        assert_eq!(open.len(), 1);
        assert_eq!(open[0].text, "Call Omar Fields");
        assert_eq!(d.ticket.status, Status::Ready);
    }

    #[test]
    fn user_steps_survive_rule_changes() {
        let store = Store::open_in_memory().unwrap();
        let t = store
            .create_ticket(&new_ticket("Call-off", &["Dana Pruitt"]), now())
            .unwrap();
        store
            .add_step(t.id, "Ask office about mileage", None, StepMaker::User)
            .unwrap();
        let d = store
            .log_event(
                &call(t.id, "Dana Pruitt", Outcome::Voicemail),
                now(),
                &RuleSettings::default(),
            )
            .unwrap();
        assert!(d
            .steps
            .iter()
            .any(|s| s.text == "Ask office about mileage" && s.done_at.is_none()));
    }

    #[test]
    fn board_columns_follow_state_and_time() {
        let store = Store::open_in_memory().unwrap();
        let a = store
            .create_ticket(&new_ticket("A", &["Dana Pruitt"]), now())
            .unwrap();
        let b = store.create_ticket(&new_ticket("B", &[]), now()).unwrap();
        store
            .log_event(
                &call(a.id, "Dana Pruitt", Outcome::Voicemail),
                now(),
                &RuleSettings::default(),
            )
            .unwrap();

        let board = store.board(now()).unwrap();
        assert_eq!(board.blocked.len(), 1);
        assert_eq!(board.ready.len(), 1);
        assert_eq!(board.ready[0].ticket.id, b.id);
        assert_eq!(
            board.blocked[0].last_event.as_ref().unwrap().outcome,
            Some(Outcome::Voicemail)
        );

        let later = now() + Duration::minutes(31);
        let board = store.board(later).unwrap();
        assert_eq!(board.overdue.len(), 1);
        assert_eq!(board.overdue[0].ticket.id, a.id);
    }

    #[test]
    fn resolve_and_snooze() {
        let store = Store::open_in_memory().unwrap();
        let t = store.create_ticket(&new_ticket("A", &[]), now()).unwrap();
        let s = store.snooze(t.id, 30, now()).unwrap();
        assert_eq!(s.status, Status::Blocked);
        assert_eq!(s.follow_up_at, Some(now() + Duration::minutes(30)));
        let r = store
            .set_status(
                t.id,
                Status::Resolved,
                Some("Covered by Omar".into()),
                now(),
            )
            .unwrap();
        assert_eq!(r.status, Status::Resolved);
        assert_eq!(r.follow_up_at, None);
        assert!(store.snooze(t.id, 30, now()).is_err());
        assert!(store.active_tickets().unwrap().is_empty());
        assert_eq!(
            store
                .closed_since(now() - Duration::hours(1))
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn transcripts_are_purged_but_entries_stay() {
        let store = Store::open_in_memory().unwrap();
        let t = store
            .create_ticket(&new_ticket("A", &["Dana Pruitt"]), now())
            .unwrap();
        let mut e = call(t.id, "Dana Pruitt", Outcome::Voicemail);
        e.at = Some(now() - Duration::days(31));
        store
            .log_event(&e, now(), &RuleSettings::default())
            .unwrap();
        store
            .log_event(
                &call(t.id, "Dana Pruitt", Outcome::Voicemail),
                now(),
                &RuleSettings::default(),
            )
            .unwrap();
        assert_eq!(store.purge_transcripts(now(), 30).unwrap(), 1);
        let d = store.detail(t.id).unwrap();
        assert_eq!(d.events.len(), 2);
        assert!(d.events[0].transcript.is_some()); // newest first
        assert!(d.events[1].transcript.is_none());
    }

    #[test]
    fn reminders_fire_once_per_follow_up() {
        let store = Store::open_in_memory().unwrap();
        let t = store.create_ticket(&new_ticket("A", &[]), now()).unwrap();
        store.snooze(t.id, 15, now()).unwrap();
        assert!(store.take_due_reminders(now()).unwrap().is_empty());
        let later = now() + Duration::minutes(16);
        assert_eq!(store.take_due_reminders(later).unwrap().len(), 1);
        assert!(store.take_due_reminders(later).unwrap().is_empty());
        // A new follow-up gets its own reminder.
        store.snooze(t.id, 15, later).unwrap();
        assert_eq!(
            store
                .take_due_reminders(later + Duration::minutes(16))
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn settings_round_trip_and_validate() {
        let store = Store::open_in_memory().unwrap();
        let mut s = store.settings().unwrap();
        s.followup_min = 20;
        store.save_settings(&s).unwrap();
        assert_eq!(store.settings().unwrap().followup_min, 20);
        s.ollama_url = "http://10.0.0.5:11434".into();
        assert!(store.save_settings(&s).is_err());
    }

    #[test]
    fn saved_settings_survive_an_update() {
        // A tickets.db from the first version, with settings saved before the
        // default model changed and a key this version doesn't know.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tickets.db");
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(MIGRATIONS[0]).unwrap();
            conn.pragma_update(None, "user_version", 1).unwrap();
            conn.execute(
                "INSERT INTO setting(key, value) VALUES('app', ?1)",
                params![
                    r#"{"ollama_enabled": true, "ollama_model": "llama3.2:3b",
                    "whisper_cli_path": "C:/whisper/whisper-cli.exe", "from_later": 1}"#
                ],
            )
            .unwrap();
        }
        // Opening it runs every newer migration, as the updated app does.
        let store = Store::open(&path, None).unwrap();
        let mut s = store.settings().unwrap();
        assert!(s.ollama_enabled);
        assert_eq!(s.ollama_model, "llama3.2:3b");
        assert_eq!(s.whisper_cli_path, "C:/whisper/whisper-cli.exe");

        // Saving one change keeps the rest, including the unknown key.
        s.followup_min = 25;
        store.save_settings(&s).unwrap();
        drop(store);
        let store = Store::open(&path, None).unwrap();
        let again = store.settings().unwrap();
        assert_eq!(again.followup_min, 25);
        assert_eq!(again.ollama_model, "llama3.2:3b");
        let raw: String = store
            .conn()
            .query_row("SELECT value FROM setting WHERE key = 'app'", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert!(raw.contains("from_later"));
    }

    #[test]
    fn migrations_are_idempotent_on_disk() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tickets.db");
        {
            let store = Store::open(&path, None).unwrap();
            store.create_ticket(&new_ticket("A", &[]), now()).unwrap();
        }
        let store = Store::open(&path, None).unwrap();
        assert_eq!(store.active_tickets().unwrap().len(), 1);
    }

    #[test]
    fn fork_links_the_new_ticket_and_logs_the_move() {
        let store = Store::open_in_memory().unwrap();
        let rules = RuleSettings::default();
        let parent = store
            .create_ticket(&new_ticket("Call-off", &["Tomas Reyes", "Joy Kim"]), now())
            .unwrap();
        let child = store
            .fork(
                parent.id,
                &fork_from("Frank Dunn", "Tomas Reyes"),
                now(),
                &rules,
            )
            .unwrap();
        assert_eq!(child.caused_by, Some(parent.id));
        assert_eq!(child.client_name.as_deref(), Some("Frank Dunn"));
        assert!(child.title.contains("Frank Dunn"));
        assert!(child.cause_note.as_deref().unwrap().contains("Ruth Alder"));

        let detail = store.detail(parent.id).unwrap();
        let moved = detail.events.last().unwrap();
        assert_eq!(moved.kind, EventKind::ShiftChange);
        assert_eq!(moved.contact_name.as_deref(), Some("Tomas Reyes"));
        let tomas = detail
            .candidates
            .iter()
            .find(|c| c.caregiver_name == "Tomas Reyes")
            .unwrap();
        assert_eq!(tomas.status, CandidateStatus::Accepted);
        assert_eq!(detail.related, vec![child.clone()]);
        let child_detail = store.detail(child.id).unwrap();
        assert_eq!(child_detail.related[0].id, parent.id);

        // Same client, blank names and closed tickets are refused.
        assert!(store
            .fork(
                parent.id,
                &fork_from("Ruth Alder", "Joy Kim"),
                now(),
                &rules
            )
            .is_err());
        assert!(store
            .fork(parent.id, &fork_from("Frank Dunn", " "), now(), &rules)
            .is_err());
        store
            .set_status(parent.id, Status::Resolved, None, now())
            .unwrap();
        assert!(store
            .fork(
                parent.id,
                &fork_from("Betty Shaw", "Joy Kim"),
                now(),
                &rules
            )
            .is_err());
    }

    #[test]
    fn update_saves_the_follow_up() {
        let store = Store::open_in_memory().unwrap();
        let mut t = store.create_ticket(&new_ticket("A", &[]), now()).unwrap();
        let at = now() + Duration::minutes(45);
        t.follow_up_at = Some(at);
        let saved = store.update_ticket(&t).unwrap();
        assert_eq!(saved.follow_up_at, Some(at));
    }

    #[test]
    fn a_version_one_database_gains_cascade_links() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tickets.db");
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(MIGRATIONS[0]).unwrap();
            conn.pragma_update(None, "user_version", 1).unwrap();
            conn.execute(
                "INSERT INTO ticket(title, ticket_type, status, priority, flagged, opened_at)
                 VALUES ('Old', 'other', 'working', 0, 0, '2026-12-01T10:00:00Z')",
                [],
            )
            .unwrap();
        }
        let store = Store::open(&path, None).unwrap();
        let t = &store.active_tickets().unwrap()[0];
        assert_eq!(t.title, "Old");
        assert_eq!(t.caused_by, None);
    }

    fn open_keys(plan: &[PlanStep]) -> Vec<&str> {
        plan.iter()
            .filter(|s| s.is_open())
            .map(|s| s.key.as_str())
            .collect()
    }

    #[test]
    fn a_new_ticket_starts_with_its_whole_plan() {
        let store = Store::open_in_memory().unwrap();
        let t = store
            .create_ticket(&new_ticket("Call-off", &["Dana Pruitt"]), now())
            .unwrap();
        let plan = store.detail(t.id).unwrap().plan;
        let texts: Vec<_> = plan.iter().map(|s| s.text.as_str()).collect();
        assert_eq!(texts.len(), plan::template(TicketType::CallOff).len());
        assert_eq!(texts[0], "Find a caregiver to cover");
        assert_eq!(*texts.last().unwrap(), "Close the ticket");
        assert!(plan.iter().all(PlanStep::is_open));
        assert!(plan.windows(2).all(|w| w[0].position < w[1].position));
    }

    #[test]
    fn a_yes_finds_the_cover_and_the_plan_moves_on() {
        let store = Store::open_in_memory().unwrap();
        let rs = RuleSettings::default();
        let t = store
            .create_ticket(
                &new_ticket("Call-off", &["Dana Pruitt", "Omar Fields"]),
                now(),
            )
            .unwrap();
        let d = store
            .log_event(&call(t.id, "Dana Pruitt", Outcome::Voicemail), now(), &rs)
            .unwrap();
        assert_eq!(open_keys(&d.plan)[0], plan::COVER);
        let d = store
            .log_event(&call(t.id, "Omar Fields", Outcome::ReachedYes), now(), &rs)
            .unwrap();
        let cover = &d.plan[0];
        assert!(cover.done_at.is_some());
        assert_eq!(cover.note.as_deref(), Some("Omar Fields said yes"));
        assert_eq!(open_keys(&d.plan)[0], "tell_client");

        // Ticking the rule's step ticks the matching stage.
        let wellsky = d
            .steps
            .iter()
            .find(|s| s.text == "Update the shift in WellSky" && s.done_at.is_none())
            .unwrap();
        store.set_step_done(wellsky.id, true, now()).unwrap();
        let d = store.detail(t.id).unwrap();
        assert!(!open_keys(&d.plan).contains(&"wellsky"));
        assert_eq!(open_keys(&d.plan)[0], "tell_client");

        // Ticking the stage ticks the rule's step that means the same.
        let tell = d.plan.iter().find(|s| s.key == "tell_client").unwrap();
        let d = store.set_plan_step(tell.id, PlanMark::Done, now()).unwrap();
        assert!(d
            .steps
            .iter()
            .filter(|s| s.text == "Confirm with the client")
            .all(|s| s.done_at.is_some()));
        assert_eq!(open_keys(&d.plan)[0], "tell_caregiver");
    }

    #[test]
    fn calls_you_add_line_up_before_the_cover_and_tick_off_from_the_log() {
        let store = Store::open_in_memory().unwrap();
        let rs = RuleSettings::default();
        let mut new = new_ticket("Double coverage", &[]);
        new.ticket_type = TicketType::ScheduleChange;
        let t = store.create_ticket(&new, now()).unwrap();
        store.add_plan_step(t.id, "Call Maria Ortiz").unwrap();
        let d = store.add_plan_step(t.id, "Call Omar Fields").unwrap();
        let keys: Vec<_> = d.plan.iter().map(|s| s.key.as_str()).collect();
        assert_eq!(keys[..4], ["new_time", "x1", "x2", plan::COVER]);
        assert!(store.add_plan_step(t.id, "  ").is_err());

        // A yes on a case with many shifts finishes that call, not the cover.
        let mut yes = call(t.id, "maria ortiz", Outcome::ReachedYes);
        yes.note = Some("Dec 25 day and night".into());
        let d = store.log_event(&yes, now(), &rs).unwrap();
        let maria = d.plan.iter().find(|s| s.key == "x1").unwrap();
        assert!(maria.done_at.is_some());
        assert_eq!(maria.note.as_deref(), Some("Dec 25 day and night"));
        assert!(d
            .plan
            .iter()
            .find(|s| s.key == plan::COVER)
            .unwrap()
            .is_open());
        // A voicemail leaves a note and keeps the call open.
        let d = store
            .log_event(&call(t.id, "Omar Fields", Outcome::Voicemail), now(), &rs)
            .unwrap();
        let omar = d.plan.iter().find(|s| s.key == "x2").unwrap();
        assert!(omar.is_open());
        assert_eq!(omar.note.as_deref(), Some("Left a voicemail"));

        // Jumping ahead skips what's open before it, notes and all.
        let alert = d.plan.iter().find(|s| s.key == "tell_client").unwrap();
        let d = store
            .set_plan_step(alert.id, PlanMark::Jump, now())
            .unwrap();
        assert_eq!(open_keys(&d.plan)[0], "tell_client");
        let omar = d.plan.iter().find(|s| s.key == "x2").unwrap();
        assert!(omar.skipped);
        assert_eq!(omar.note.as_deref(), Some("Left a voicemail"));
        assert!(
            d.plan
                .iter()
                .find(|s| s.key == plan::COVER)
                .unwrap()
                .skipped
        );
        // The steps already done stay done.
        assert!(d
            .plan
            .iter()
            .find(|s| s.key == "x1")
            .unwrap()
            .done_at
            .is_some());
    }

    #[test]
    fn a_freed_caregiver_branches_into_other_cases_and_a_moved_one_leaves_a_path() {
        let store = Store::open_in_memory().unwrap();
        let rs = RuleSettings::default();
        let mut new = new_ticket("Double coverage", &[]);
        new.ticket_type = TicketType::ScheduleChange;
        new.client_name = Some("Carol Webb".into());
        let a = store.create_ticket(&new, now()).unwrap();
        let b = store
            .create_ticket(&new_ticket("Friday", &[]), now())
            .unwrap();
        let mut pause = new_ticket("Away for the week", &[]);
        pause.ticket_type = TicketType::ClientPause;
        pause.client_name = Some("Walter Kim".into());
        let c = store.create_ticket(&pause, now()).unwrap();

        let offer = |to: Vec<i64>| Offer {
            caregiver_name: "Tasha Reed".into(),
            to_tickets: to,
        };
        assert!(store.offer(c.id, &offer(vec![c.id]), now()).is_err());
        let d = store.offer(c.id, &offer(vec![a.id, b.id]), now()).unwrap();
        let from = d
            .plan
            .iter()
            .find(|s| s.text == "Offer Tasha Reed other shifts")
            .unwrap();
        assert!(from.done_at.is_some());
        assert_eq!(d.links.len(), 2);
        assert!(d.links.iter().all(|l| l.from_step == from.id));
        let a_detail = store.detail(a.id).unwrap();
        let ask = a_detail
            .plan
            .iter()
            .find(|s| s.text == "Ask Tasha Reed to take a shift")
            .unwrap();
        assert_eq!(a_detail.links[0].to_step, ask.id);
        assert_eq!(a_detail.links[0].from_client.as_deref(), Some("Walter Kim"));

        // Pulling a caregiver from her regular client opens a short plan
        // there, with an arrow from the call that moved her.
        store.add_plan_step(a.id, "Call Keisha Lamb").unwrap();
        let child = store
            .fork(a.id, &fork_from("Ann Lowe", "Keisha Lamb"), now(), &rs)
            .unwrap();
        let child = store.detail(child.id).unwrap();
        let texts: Vec<_> = child.plan.iter().map(|s| s.text.as_str()).collect();
        assert_eq!(texts[..2], ["Find coverage", "Alert the family"]);
        assert_eq!(child.links.len(), 1);
        let a_detail = store.detail(a.id).unwrap();
        let keisha = a_detail
            .plan
            .iter()
            .find(|s| s.text == "Call Keisha Lamb")
            .unwrap();
        assert!(keisha.done_at.is_some());
        assert_eq!(child.links[0].from_step, keisha.id);
        assert_eq!(child.links[0].to_step, child.plan[0].id);

        let board = store.plans(now()).unwrap();
        assert_eq!(board.links.len(), 3);
        // Links to a closed case drop off the board.
        store
            .set_status(b.id, Status::Resolved, None, now())
            .unwrap();
        assert_eq!(store.plans(now()).unwrap().links.len(), 2);
    }

    #[test]
    fn stages_can_be_skipped_reopened_and_closed_by_resolving() {
        let store = Store::open_in_memory().unwrap();
        let t = store
            .create_ticket(&new_ticket("Call-off", &[]), now())
            .unwrap();
        let plan = store.detail(t.id).unwrap().plan;
        let d = store
            .set_plan_step(plan[0].id, PlanMark::Skipped, now())
            .unwrap();
        assert!(d.plan[0].skipped);
        let d = store
            .set_plan_step(plan[0].id, PlanMark::Open, now())
            .unwrap();
        assert!(d.plan[0].is_open());

        let close = plan.last().unwrap();
        assert!(store
            .set_plan_step(close.id, PlanMark::Done, now())
            .is_err());
        store
            .set_status(t.id, Status::Resolved, None, now())
            .unwrap();
        let d = store.detail(t.id).unwrap();
        assert!(d.plan.last().unwrap().done_at.is_some());
        assert!(store
            .set_plan_step(plan[0].id, PlanMark::Done, now())
            .is_err());
    }

    #[test]
    fn plans_list_open_tickets_with_their_actions() {
        let store = Store::open_in_memory().unwrap();
        let rs = RuleSettings::default();
        let a = store
            .create_ticket(&new_ticket("First", &["Dana Pruitt", "Omar Fields"]), now())
            .unwrap();
        let b = store
            .create_ticket(&new_ticket("Second", &[]), now())
            .unwrap();
        store
            .log_event(&call(a.id, "Dana Pruitt", Outcome::Voicemail), now(), &rs)
            .unwrap();
        store
            .set_status(b.id, Status::Resolved, None, now())
            .unwrap();
        let lanes = store.plans(now()).unwrap().lanes;
        assert_eq!(lanes.len(), 1);
        assert_eq!(lanes[0].ticket.id, a.id);
        assert!(!lanes[0].actions.is_empty());
        assert!(lanes[0].actions.iter().all(|s| s.done_at.is_none()));
        assert!(lanes[0].last_event.is_some());
    }

    #[test]
    fn an_older_database_gives_open_tickets_a_plan() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tickets.db");
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(MIGRATIONS[0]).unwrap();
            conn.execute_batch(MIGRATIONS[1]).unwrap();
            conn.pragma_update(None, "user_version", 2).unwrap();
            conn.execute_batch(
                "INSERT INTO ticket(id, title, ticket_type, status, priority, flagged, opened_at)
                 VALUES (1, 'Covered', 'call_off', 'working', 0, 0, '2026-12-01T10:00:00Z'),
                        (2, 'Done', 'call_off', 'resolved', 0, 0, '2026-12-01T10:00:00Z');
                 INSERT INTO ticket_candidate(ticket_id, caregiver_name, rank, status)
                 VALUES (1, 'Dana Pruitt', 1, 'accepted');",
            )
            .unwrap();
        }
        let store = Store::open(&path, None).unwrap();
        let plan = store.detail(1).unwrap().plan;
        assert_eq!(plan.len(), plan::template(TicketType::CallOff).len());
        assert!(plan[0].done_at.is_some());
        assert!(plan[1].is_open());
        assert!(store.detail(2).unwrap().plan.is_empty());
    }
}
