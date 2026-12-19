// Mirrors the Rust types in src-tauri/src/models.rs, settings.rs, memo.rs.
// Times are ISO strings in UTC.

export type TicketType =
  | "call_off"
  | "new_client"
  | "schedule_change"
  | "caregiver_issue"
  | "client_issue"
  | "client_pause"
  | "other";
export type Status = "open" | "working" | "blocked" | "ready" | "resolved" | "cancelled";
export type EventKind =
  | "call_out"
  | "call_in"
  | "text_out"
  | "text_in"
  | "voicemail_left"
  | "shift_change"
  | "email"
  | "note";
export type Outcome =
  | "reached_yes"
  | "reached_no"
  | "voicemail"
  | "no_answer"
  | "will_call_back"
  | "wrong_number";
export type EventSource = "manual" | "voice" | "call_recording" | "import";
export type CandidateStatus = "untried" | "trying" | "declined" | "accepted" | "no_response";
export type StepMaker = "rule" | "user" | "ai";
export type Column = "overdue" | "ready" | "blocked" | "working";
export type Role = "caregiver" | "client" | "other";

export interface Ticket {
  id: number;
  title: string;
  ticket_type: TicketType;
  client_ref: string | null;
  client_name: string | null;
  shift_ref: string | null;
  shift_start: string | null;
  status: Status;
  waiting_on: string | null;
  follow_up_at: string | null;
  priority: number;
  flagged: boolean;
  opened_at: string;
  closed_at: string | null;
  outcome_note: string | null;
  /** The ticket whose fix opened this one (a caregiver moved off this client). */
  caused_by: number | null;
  cause_note: string | null;
}

export interface TicketEvent {
  id: number;
  ticket_id: number;
  at: string;
  kind: EventKind;
  contact_ref: string | null;
  contact_name: string | null;
  phone: string | null;
  outcome: Outcome | null;
  note: string | null;
  source: EventSource;
  transcript: string | null;
}

export interface Candidate {
  id: number;
  ticket_id: number;
  caregiver_ref: string | null;
  caregiver_name: string;
  phone: string | null;
  rank: number;
  status: CandidateStatus;
}

export interface NextStep {
  id: number;
  ticket_id: number;
  text: string;
  due_at: string | null;
  done_at: string | null;
  made_by: StepMaker;
}

export interface NewCandidate {
  caregiver_ref: string | null;
  caregiver_name: string;
  phone: string | null;
}

export interface NewTicket {
  title: string;
  ticket_type: TicketType;
  client_ref: string | null;
  client_name: string | null;
  shift_ref: string | null;
  shift_start: string | null;
  priority: number;
  candidates: NewCandidate[];
  caused_by?: number | null;
  cause_note?: string | null;
}

/** Moving a caregiver off another client's shift to cover a ticket. */
export interface Fork {
  caregiver_name: string;
  caregiver_ref: string | null;
  from_client_name: string;
  from_client_ref: string | null;
  shift_start: string | null;
  shift_ref: string | null;
  note: string | null;
}

/** One stage of a ticket's plan. */
export interface PlanStep {
  id: number;
  ticket_id: number;
  position: number;
  /** Short name the app matches on, such as "cover" or "wellsky". */
  key: string;
  text: string;
  done_at: string | null;
  skipped: boolean;
  /** What finished it, such as "Dana Holt said yes". */
  note: string | null;
}

/** "jump" makes a step the one you're on, skipping the open ones before it. */
export type PlanMark = "done" | "skipped" | "open" | "jump";

/** An arrow from a step in one case to a step in another, such as a caregiver
 * who frees up in one case and is asked to cover in the next. */
export interface PlanLink {
  from_step: number;
  to_step: number;
  from_ticket: number;
  to_ticket: number;
  from_client: string | null;
  to_client: string | null;
  from_text: string;
  to_text: string;
}

/** Every open case's plan, and the arrows between them. */
export interface PlanBoard {
  lanes: PlanLane[];
  links: PlanLink[];
}

/** A caregiver who is free to take shifts in other cases. */
export interface Offer {
  caregiver_name: string;
  to_tickets: number[];
}

/** One row of the plans view: an open ticket, its plan and what to do now. */
export interface PlanLane {
  ticket: Ticket;
  column: Column;
  plan: PlanStep[];
  /** Open next steps that aren't already stages of the plan, soonest first. */
  actions: NextStep[];
  last_event: TicketEvent | null;
}

export interface NewEvent {
  ticket_id: number;
  at: string | null;
  kind: EventKind;
  contact_ref: string | null;
  contact_name: string | null;
  phone: string | null;
  outcome: Outcome | null;
  note: string | null;
  source: EventSource;
  transcript: string | null;
  follow_up_at: string | null;
  next_step: string | null;
}

export interface TicketDetail {
  ticket: Ticket;
  events: TicketEvent[];
  candidates: Candidate[];
  steps: NextStep[];
  /** The ticket this one came from and the ones it led to, oldest first. */
  related: Ticket[];
  /** The ticket's plan, in order. */
  plan: PlanStep[];
  /** Arrows into and out of this ticket's plan from other cases. */
  links: PlanLink[];
}

export interface BoardCard {
  ticket: Ticket;
  column: Column;
  last_event: TicketEvent | null;
  next_step: NextStep | null;
}

export interface Board {
  overdue: BoardCard[];
  ready: BoardCard[];
  blocked: BoardCard[];
  working: BoardCard[];
}

export interface Settings {
  followup_min: number;
  urgent_followup_min: number;
  urgent_window_hours: number;
  callback_min: number;
  transcript_retention_days: number;
  whisper_cli_path: string;
  whisper_model_path: string;
  ollama_enabled: boolean;
  ollama_url: string;
  ollama_model: string;
  ptt_shortcut: string;
  type_shortcut: string;
  agency_approved_recording: boolean;
  greeting_recording_enabled: boolean;
  greeting_phrase: string;
  wake_command: string;
  silence_stop_secs: number;
  mic_device: string;
  wellsky_db_path: string;
  wellsky_people_query: string;
  notifications_enabled: boolean;
}

export interface TicketMatch {
  ticket_id: number;
  title: string;
  score: number;
  reason: string;
}

export interface MemoDraft {
  transcript: string;
  kind: EventKind | null;
  outcome: Outcome | null;
  contact_name: string | null;
  contact_ref: string | null;
  phone: string | null;
  client_name: string | null;
  /** The client's id in your client list, when the name matched one. */
  client_ref: string | null;
  /** The memo names a client with no open ticket who isn't in your client list. */
  client_is_new: boolean;
  at: string | null;
  follow_up_at: string | null;
  note: string | null;
  next_step: string | null;
  ticket_matches: TicketMatch[];
  filled_by: string;
  warning: string | null;
}

export interface VoiceStatus {
  active: boolean;
  mode: "memo" | "call" | null;
  started_at: string | null;
  transcribing: boolean;
  wake_listener_running: boolean;
}

export interface Person {
  person_ref: string | null;
  name: string;
  phone: string | null;
  role: Role;
}

export interface EndOfDay {
  open: BoardCard[];
  closed_today: Ticket[];
}

export type AppEvent =
  | "voice-state"
  | "voice-level"
  | "memo-draft"
  | "voice-error"
  | "voice-discarded"
  | "open-type-memo"
  | "board-changed"
  | "update-progress";

/** What a check for updates found. */
export interface UpdateInfo {
  /** Version running now. */
  current: string;
  /** Newer version on offer, or null when this one is the newest. */
  available: string | null;
  notes: string | null;
}

/** Bytes downloaded so far while an update downloads. */
export interface UpdateProgress {
  downloaded: number;
  total: number | null;
}
