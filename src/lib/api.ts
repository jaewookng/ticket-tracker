import type {
  AppEvent,
  Board,
  Candidate,
  CandidateStatus,
  EndOfDay,
  Fork,
  MemoDraft,
  NewCandidate,
  NewEvent,
  NewTicket,
  NextStep,
  Offer,
  PlanBoard,
  PlanMark,
  Person,
  Settings,
  Status,
  Ticket,
  TicketDetail,
  UpdateInfo,
  VoiceStatus,
} from "./types";

/** Everything the screens need from the back end. */
export interface Api {
  /** True for the browser preview with sample data. */
  readonly demo: boolean;
  now(): number;
  getBoard(): Promise<Board>;
  getTicket(id: number): Promise<TicketDetail>;
  createTicket(ticket: NewTicket): Promise<Ticket>;
  updateTicket(ticket: Ticket): Promise<Ticket>;
  setStatus(id: number, status: Status, note?: string | null): Promise<Ticket>;
  snooze(id: number, minutes: number): Promise<Ticket>;
  logEvent(event: NewEvent): Promise<TicketDetail>;
  /** Covers a ticket with a caregiver from another client; returns the new ticket for that client's shift. */
  forkTicket(ticketId: number, fork: Fork): Promise<Ticket>;
  /** Every open ticket with its plan, most pressing first, and the arrows between them. */
  getPlans(): Promise<PlanBoard>;
  /** Marks a plan step done, skipped or open again, or jumps ahead to it. */
  setPlanStep(id: number, mark: PlanMark): Promise<TicketDetail>;
  /** Adds a step of your own to a ticket's plan, such as the next caregiver to call. */
  addPlanStep(ticketId: number, text: string): Promise<TicketDetail>;
  /** Offers a caregiver who freed up in this case to other open cases. */
  offerCaregiver(ticketId: number, offer: Offer): Promise<TicketDetail>;
  addStep(ticketId: number, text: string, dueAt?: string | null): Promise<NextStep>;
  setStepDone(id: number, done: boolean): Promise<void>;
  addCandidate(ticketId: number, candidate: NewCandidate): Promise<Candidate>;
  setCandidateStatus(id: number, status: CandidateStatus): Promise<void>;
  removeCandidate(id: number): Promise<void>;
  getSettings(): Promise<Settings>;
  saveSettings(settings: Settings): Promise<Settings>;
  listMicrophones(): Promise<string[]>;
  parseMemo(text: string): Promise<MemoDraft>;
  startCallRecording(): Promise<void>;
  stopRecording(keep: boolean): Promise<void>;
  voiceStatus(): Promise<VoiceStatus>;
  endOfDay(): Promise<EndOfDay>;
  listPeople(): Promise<Person[]>;
  testWellsky(path: string, query: string): Promise<number>;
  testOllama(settings: Settings): Promise<MemoDraft>;
  hideWindow(): Promise<void>;
  /** Starts recording the greeting from Settings, with the microphone picked on the form. */
  startPhraseRecording(settings: Settings): Promise<void>;
  /** Ends the greeting recording; with keep, returns the words heard, turned into text on this computer. */
  stopPhraseRecording(settings: Settings, keep: boolean): Promise<string | null>;
  /** Asks the update address whether a newer version is out. */
  checkForUpdate(): Promise<UpdateInfo>;
  /** Downloads and installs the update found by the last check, then restarts the app. */
  installUpdate(): Promise<void>;
  on<T>(event: AppEvent, handler: (payload: T) => void): Promise<() => void>;
}

function inTauri(): boolean {
  return typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;
}

let current: Promise<Api> | null = null;

/** The real back end inside the app, or sample data in a plain browser. */
export function getApi(): Promise<Api> {
  current ??= inTauri()
    ? import("./tauriApi").then((m) => m.tauriApi)
    : import("./mockApi").then((m) => m.createMockApi());
  return current;
}

/** Error text from a failed call. */
export function errorText(e: unknown): string {
  if (typeof e === "string") return e;
  if (e instanceof Error) return e.message;
  return "Something went wrong.";
}
