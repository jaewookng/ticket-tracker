// Browser preview only: serves the sample data that the Rust back end
// computed (see src-tauri/src/bin/export_demo.rs). Edits stay in memory and
// skip the real rules, so use the app itself for anything that matters.
import type { Api } from "./api";
import demo from "./demo-data.json";
import { CLOSE, COVER, CUSTOM, callResult, finishedBy, isCustom, keyForStep, names } from "./plan";
import { shiftLabel } from "./format";
import type {
  AppEvent,
  Board,
  BoardCard,
  Column,
  EndOfDay,
  MemoDraft,
  PlanBoard,
  PlanLane,
  PlanLink,
  PlanStep,
  Settings,
  Ticket,
  TicketDetail,
  VoiceStatus,
} from "./types";

type Handler = (payload: unknown) => void;

interface DemoData {
  now: string;
  board: Board;
  details: Record<string, TicketDetail>;
  closed_today: Ticket[];
  settings: Settings;
  /** Each ticket type's plan, as [key, text] pairs. */
  templates: Record<string, [string, string][]>;
  /** The plan for a shift left open by a caregiver who moved. */
  cascade_template: [string, string][];
  plans: PlanBoard;
}

const clone = <T>(v: T): T => structuredClone(v);

export function createMockApi(): Api {
  const data = clone(demo as unknown as DemoData);
  const demoNow = new Date(data.now).getTime();
  // "?frozen" pins the clock to the moment the sample was made (for
  // screenshots); otherwise the sample's times move with the real clock.
  const frozen = new URLSearchParams(location.search).has("frozen");
  const clock = () => (frozen ? demoNow : Date.now());
  const shift = frozen ? 0 : Date.now() - demoNow;
  const move = (iso: string | null) => (iso ? new Date(new Date(iso).getTime() + shift).toISOString() : iso);
  const shiftTicket = (t: Ticket) => {
    t.shift_start = move(t.shift_start);
    t.follow_up_at = move(t.follow_up_at);
    t.opened_at = move(t.opened_at)!;
    t.closed_at = move(t.closed_at);
  };
  if (shift !== 0) {
    for (const d of Object.values(data.details)) {
      shiftTicket(d.ticket);
      d.events.forEach((e) => (e.at = move(e.at)!));
      d.steps.forEach((s) => {
        s.due_at = move(s.due_at);
        s.done_at = move(s.done_at);
      });
      d.plan.forEach((s) => (s.done_at = move(s.done_at)));
    }
    data.closed_today.forEach(shiftTicket);
  }

  const links: PlanLink[] = clone(data.plans.links);
  let settings = clone(data.settings);
  let nextId = 1000;
  const handlers = new Map<AppEvent, Set<Handler>>();
  let voice: VoiceStatus = {
    active: false,
    mode: null,
    started_at: null,
    transcribing: false,
    wake_listener_running: false,
  };

  const emit = (event: AppEvent, payload: unknown) => handlers.get(event)?.forEach((h) => h(payload));

  const columnFor = (t: Ticket, now: number): Column => {
    if (t.follow_up_at && new Date(t.follow_up_at).getTime() <= now) return "overdue";
    if (t.status === "blocked") return "blocked";
    if (t.status === "working") return "working";
    return "ready";
  };

  const board = (): Board => {
    const now = clock();
    const b: Board = { overdue: [], ready: [], blocked: [], working: [] };
    for (const d of Object.values(data.details)) {
      const t = d.ticket;
      if (t.status === "resolved" || t.status === "cancelled") continue;
      const column = columnFor(t, now);
      const card: BoardCard = {
        ticket: t,
        column,
        last_event: d.events[0] ?? null,
        next_step: d.steps.find((s) => !s.done_at) ?? null,
      };
      b[column].push(card);
    }
    const key = (c: BoardCard) => [
      c.ticket.flagged ? 0 : 1,
      c.ticket.follow_up_at ? new Date(c.ticket.follow_up_at).getTime() : Infinity,
      c.ticket.shift_start ? new Date(c.ticket.shift_start).getTime() : Infinity,
      c.ticket.id,
    ];
    for (const col of Object.values(b) as BoardCard[][]) {
      col.sort((x, y) => {
        const a = key(x);
        const c = key(y);
        for (let i = 0; i < a.length; i++) if (a[i] !== c[i]) return a[i] < c[i] ? -1 : 1;
        return 0;
      });
    }
    return b;
  };

  const isClosed = (t: Ticket) => t.status === "resolved" || t.status === "cancelled";
  const stamp = () => new Date(clock()).toISOString();

  const isOpen = (s: PlanStep) => !s.done_at && !s.skipped;

  /** Skips the open steps before `position`, only yours when `customOnly`. */
  const skipBefore = (d: TicketDetail, position: number, customOnly: boolean) => {
    for (const s of d.plan)
      if (s.position < position && isOpen(s) && s.key !== CLOSE && (!customOnly || isCustom(s.key))) s.skipped = true;
  };

  /** Ticks a stage by key if it's still open, as the back end does. */
  const finishStage = (d: TicketDetail, key: string, note: string | null) => {
    const s = d.plan.find((p) => p.key === key && isOpen(p));
    if (s) {
      s.done_at = stamp();
      s.note = note;
      skipBefore(d, s.position, true);
    }
  };

  /** Adds a step of your own, placed as plan.rs places it. */
  const insertCustom = (d: TicketDetail, text: string, done: string | null = null): PlanStep => {
    if (!text.trim()) throw new Error("A step needs a few words.");
    let at = d.plan.findIndex((s) => s.key === COVER && isOpen(s));
    if (at < 0) at = d.plan.findIndex(isOpen);
    if (at < 0) at = d.plan.length;
    const n = Math.max(0, ...d.plan.filter((s) => isCustom(s.key)).map((s) => Number(s.key.slice(1)))) + 1;
    const step: PlanStep = {
      id: nextId++,
      ticket_id: d.ticket.id,
      position: 0,
      key: `${CUSTOM}${n}`,
      text: text.trim(),
      done_at: done === null ? null : stamp(),
      skipped: false,
      note: done,
    };
    d.plan.splice(at, 0, step);
    d.plan.forEach((s, i) => (s.position = i));
    return step;
  };

  const linkFor = (from: PlanStep, to: PlanStep): PlanLink => ({
    from_step: from.id,
    to_step: to.id,
    from_ticket: from.ticket_id,
    to_ticket: to.ticket_id,
    from_client: detail(from.ticket_id).ticket.client_name,
    to_client: detail(to.ticket_id).ticket.client_name,
    from_text: from.text,
    to_text: to.text,
  });

  const withLinks = (d: TicketDetail): TicketDetail => ({
    ...d,
    links: links.filter((l) => l.from_ticket === d.ticket.id || l.to_ticket === d.ticket.id),
  });

  const columnRank: Record<Column, number> = { overdue: 0, ready: 1, working: 2, blocked: 3 };

  const plans = (): PlanBoard => {
    const lanes = planLanes();
    const open = new Set(lanes.map((l) => l.ticket.id));
    return { lanes, links: links.filter((l) => open.has(l.from_ticket) && open.has(l.to_ticket)) };
  };

  const planLanes = (): PlanLane[] => {
    const now = clock();
    const order = (t: Ticket) => [
      t.flagged ? 0 : 1,
      t.follow_up_at ? new Date(t.follow_up_at).getTime() : Infinity,
      t.shift_start ? new Date(t.shift_start).getTime() : Infinity,
      t.id,
    ];
    return Object.values(data.details)
      .filter((d) => !isClosed(d.ticket))
      .map((d) => ({
        ticket: d.ticket,
        column: columnFor(d.ticket, now),
        plan: d.plan,
        actions: d.steps.filter((s) => {
          if (s.done_at) return false;
          const key = keyForStep(s.text);
          return !key || !d.plan.some((p) => p.key === key);
        }),
        last_event: d.events[0] ?? null,
      }))
      .sort((a, b) => {
        const x = [columnRank[a.column], ...order(a.ticket)];
        const y = [columnRank[b.column], ...order(b.ticket)];
        for (let i = 0; i < x.length; i++) if (x[i] !== y[i]) return x[i] < y[i] ? -1 : 1;
        return 0;
      });
  };

  const detail = (id: number): TicketDetail => {
    const d = data.details[String(id)];
    if (!d) throw new Error("That ticket no longer exists.");
    return d;
  };

  const sampleDraft = (text: string): MemoDraft => ({
    transcript: text,
    kind: "call_out",
    outcome: "voicemail",
    contact_name: "Omar Fields",
    contact_ref: null,
    phone: null,
    client_name: "Ruth Alder",
    client_ref: null,
    client_is_new: false,
    at: new Date(clock() - 3 * 60_000).toISOString(),
    follow_up_at: new Date(clock() + 20 * 60_000).toISOString(),
    note: "Left voicemail about Friday 8 AM",
    next_step: "Call Keisha Lamb",
    ticket_matches: [
      {
        ticket_id: 4,
        title: "Call-off: Friday 8 AM, Ruth Alder",
        score: 1.9,
        reason: "Omar Fields is on the call list, client Ruth Alder",
      },
      { ticket_id: 6, title: "Call-off: Friday 9 AM, Joan Pike", score: 0.97, reason: "Omar Fields is on the call list" },
    ],
    filled_by: "ollama",
    warning: null,
  });

  const api: Api = {
    demo: true,
    now: clock,
    getBoard: async () => clone(board()),
    getTicket: async (id) => {
      const d = detail(id);
      const related = Object.values(data.details)
        .map((x) => x.ticket)
        .filter((x) => x.id === d.ticket.caused_by || x.caused_by === id)
        .sort((a, b) => a.opened_at.localeCompare(b.opened_at));
      return clone({ ...withLinks(d), related });
    },
    createTicket: async (n) => {
      const id = nextId++;
      const ticket: Ticket = {
        id,
        title: n.title,
        ticket_type: n.ticket_type,
        client_ref: n.client_ref,
        client_name: n.client_name,
        shift_ref: n.shift_ref,
        shift_start: n.shift_start,
        status: "open",
        waiting_on: null,
        follow_up_at: null,
        priority: n.priority,
        flagged: false,
        opened_at: new Date(clock()).toISOString(),
        closed_at: null,
        outcome_note: null,
        caused_by: n.caused_by ?? null,
        cause_note: n.cause_note ?? null,
      };
      const stages = n.caused_by ? data.cascade_template : (data.templates[n.ticket_type] ?? []);
      const plan: PlanStep[] = stages.map(([key, text], i) => ({
        id: nextId++,
        ticket_id: id,
        position: i,
        key,
        text,
        done_at: null,
        skipped: false,
        note: null,
      }));
      data.details[String(id)] = {
        ticket,
        events: [],
        steps: [],
        related: [],
        plan,
        links: [],
        candidates: n.candidates.map((c, i) => ({
          ...c,
          id: nextId++,
          ticket_id: id,
          rank: i + 1,
          status: "untried",
        })),
      };
      return clone(ticket);
    },
    updateTicket: async (t) => {
      detail(t.id).ticket = clone(t);
      return clone(t);
    },
    setStatus: async (id, status, note = null) => {
      const t = detail(id).ticket;
      t.status = status;
      if (status === "resolved" || status === "cancelled") {
        t.closed_at = new Date().toISOString();
        t.outcome_note = note;
        t.follow_up_at = null;
        t.waiting_on = null;
        if (status === "resolved") finishStage(detail(id), CLOSE, null);
      }
      return clone(t);
    },
    snooze: async (id, minutes) => {
      const t = detail(id).ticket;
      t.status = "blocked";
      t.follow_up_at = new Date(Date.now() + minutes * 60_000).toISOString();
      return clone(t);
    },
    logEvent: async (e) => {
      const d = detail(e.ticket_id);
      d.events.unshift({
        id: nextId++,
        ticket_id: e.ticket_id,
        at: e.at ?? new Date().toISOString(),
        kind: e.kind,
        contact_ref: e.contact_ref,
        contact_name: e.contact_name,
        phone: e.phone,
        outcome: e.outcome,
        note: e.note,
        source: e.source,
        transcript: e.transcript,
      });
      if (d.ticket.status === "open") d.ticket.status = "working";
      if (!isClosed(d.ticket)) {
        const result = callResult(e);
        const who = e.contact_name ?? "";
        const call = d.plan.find((s) => isOpen(s) && isCustom(s.key) && names(s.text, who));
        if (result && call) {
          call.done_at = result[0] ? stamp() : null;
          call.note = result[1];
        }
        for (const [key, note] of finishedBy(d.ticket.ticket_type, e)) finishStage(d, key, note);
      }
      return clone(withLinks(d));
    },
    forkTicket: async (ticketId, f) => {
      const parent = detail(ticketId);
      const when = f.shift_start ? ` ${shiftLabel(f.shift_start, clock())}` : "";
      const child = await api.createTicket({
        title: `Open shift:${when}, ${f.from_client_name}`,
        ticket_type: "call_off",
        client_ref: f.from_client_ref,
        client_name: f.from_client_name,
        shift_ref: f.shift_ref,
        shift_start: f.shift_start,
        priority: parent.ticket.priority,
        candidates: [],
        caused_by: ticketId,
        cause_note: `${f.caregiver_name} moved to cover ${parent.ticket.client_name ?? parent.ticket.title}`,
      });
      const moved = f.note?.trim() ? `From ${f.from_client_name}: ${f.note.trim()}` : `Moving over from ${f.from_client_name}`;
      let ask = parent.plan.find((s) => isCustom(s.key) && isOpen(s) && names(s.text, f.caregiver_name));
      if (ask) {
        ask.done_at = stamp();
        ask.note = moved;
      } else ask = insertCustom(parent, `Ask ${f.caregiver_name} from ${f.from_client_name}`, moved);
      links.push(linkFor(ask, detail(child.id).plan[0]));
      await api.logEvent({
        ticket_id: ticketId,
        at: new Date(clock()).toISOString(),
        kind: "shift_change",
        contact_ref: f.caregiver_ref,
        contact_name: f.caregiver_name,
        phone: null,
        outcome: null,
        note: [`${f.caregiver_name} moves over from ${f.from_client_name}'s shift`, f.note].filter(Boolean).join(". "),
        source: "manual",
        transcript: null,
        follow_up_at: null,
        next_step: null,
      });
      return child;
    },
    getPlans: async () => clone(plans()),
    setPlanStep: async (id, mark) => {
      const d = Object.values(data.details).find((x) => x.plan.some((p) => p.id === id));
      const s = d?.plan.find((p) => p.id === id);
      if (!d || !s) throw new Error("That step no longer exists.");
      if (isClosed(d.ticket)) throw new Error("This ticket is closed.");
      if (s.key === CLOSE && mark === "done") throw new Error("Resolve the ticket to finish its last step.");
      s.skipped = mark === "skipped";
      s.done_at = mark === "done" ? stamp() : null;
      if (mark === "done") {
        skipBefore(d, s.position, true);
        d.steps.forEach((x) => {
          if (!x.done_at && keyForStep(x.text) === s.key) x.done_at = s.done_at;
        });
      }
      if (mark === "jump") skipBefore(d, s.position, false);
      return clone(withLinks(d));
    },
    addPlanStep: async (ticketId, text) => {
      const d = detail(ticketId);
      if (isClosed(d.ticket)) throw new Error("This ticket is closed.");
      insertCustom(d, text);
      return clone(withLinks(d));
    },
    offerCaregiver: async (ticketId, offer) => {
      const who = offer.caregiver_name.trim();
      if (!who) throw new Error("Say which caregiver is free.");
      const targets = [...new Set(offer.to_tickets)].filter((t) => t !== ticketId);
      if (!targets.length) throw new Error("Pick at least one other case to offer them to.");
      const d = detail(ticketId);
      const asks = targets.map((t) => insertCustom(detail(t), `Ask ${who} to take a shift`));
      const from = insertCustom(
        d,
        `Offer ${who} other shifts`,
        `Asking about ${asks.length} other ${asks.length === 1 ? "case" : "cases"}`,
      );
      for (const to of asks) links.push(linkFor(from, to));
      return clone(withLinks(d));
    },
    addStep: async (ticketId, text, dueAt = null) => {
      const step = { id: nextId++, ticket_id: ticketId, text, due_at: dueAt, done_at: null, made_by: "user" as const };
      detail(ticketId).steps.push(step);
      return clone(step);
    },
    setStepDone: async (id, done) => {
      for (const d of Object.values(data.details)) {
        const s = d.steps.find((x) => x.id === id);
        if (!s) continue;
        s.done_at = done ? stamp() : null;
        const key = keyForStep(s.text);
        if (done && key && key !== CLOSE) finishStage(d, key, null);
      }
    },
    addCandidate: async (ticketId, c) => {
      const d = detail(ticketId);
      const cand = { ...c, id: nextId++, ticket_id: ticketId, rank: d.candidates.length + 1, status: "untried" as const };
      d.candidates.push(cand);
      return clone(cand);
    },
    setCandidateStatus: async (id, status) => {
      for (const d of Object.values(data.details)) {
        const c = d.candidates.find((x) => x.id === id);
        if (c) c.status = status;
      }
    },
    removeCandidate: async (id) => {
      for (const d of Object.values(data.details)) d.candidates = d.candidates.filter((x) => x.id !== id);
    },
    getSettings: async () => clone(settings),
    saveSettings: async (s) => {
      settings = clone(s);
      return clone(s);
    },
    listMicrophones: async () => ["Headset Microphone (Jabra Evolve2 40)", "Microphone Array (Realtek Audio)"],
    parseMemo: async (text) => sampleDraft(text),
    startCallRecording: async () => {
      voice = { ...voice, active: true, mode: "call", started_at: new Date().toISOString() };
      emit("voice-state", voice);
    },
    stopRecording: async () => {
      voice = { ...voice, active: false, mode: null, started_at: null };
      emit("voice-state", voice);
    },
    voiceStatus: async () => clone(voice),
    endOfDay: async (): Promise<EndOfDay> => {
      const b = board();
      return clone({ open: [...b.overdue, ...b.ready, ...b.blocked, ...b.working], closed_today: data.closed_today });
    },
    listPeople: async () => [],
    testWellsky: async () => 0,
    testOllama: async () => sampleDraft("Called Sam at 2:15, left voicemail"),
    hideWindow: async () => {},
    startPhraseRecording: async () => {},
    stopPhraseRecording: async (_s, keep) => (keep ? "Thank you for calling, how can I help you?" : null),
    checkForUpdate: async () => ({ current: "0.1.1", available: null, notes: null }),
    installUpdate: async () => {},
    on: async (event, handler) => {
      const set = handlers.get(event) ?? new Set<Handler>();
      set.add(handler as Handler);
      handlers.set(event, set);
      return () => set.delete(handler as Handler);
    },
  };

  // Lets the preview show the voice screens without a microphone.
  (window as unknown as { __tt: unknown }).__tt = {
    emit,
    sampleDraft,
    now: clock,
    setVoice(v: Partial<VoiceStatus>) {
      voice = { ...voice, ...v };
      emit("voice-state", voice);
    },
  };
  return api;
}
