import type { BoardCard, MemoDraft, Person } from "./types";

/** Lower case, titles and punctuation dropped, so "Mrs. Alder" finds "Alder". */
export function nameKey(name: string): string {
  return name
    .toLowerCase()
    .replace(/\b(mrs?|ms|miss|mr)\.?\s+/g, "")
    .replace(/[^a-z0-9' ]+/g, " ")
    .replace(/\s+/g, " ")
    .trim();
}

function sameClient(a: string, b: string): boolean {
  const x = nameKey(a);
  const y = nameKey(b);
  if (!x || !y) return false;
  if (x === y) return true;
  // "Alder" said in a memo is the same client as "Ruth Alder" on a ticket.
  const xs = x.split(" ");
  const ys = y.split(" ");
  return xs.length === 1 ? ys.includes(xs[0]) : ys.length === 1 && xs.includes(ys[0]);
}

/** True when some open ticket is for this client. */
export function hasOpenTicket(client: string, cards: BoardCard[]): boolean {
  return cards.some((c) => !!c.ticket.client_name && sameClient(client, c.ticket.client_name));
}

/**
 * Clients to suggest when you type a name for a new ticket: everyone in your
 * client list (from the WellSky link in Settings, once it's set up) plus the
 * clients on open tickets, without repeats. With no client list it still
 * works: you type any name and the ticket is made under it.
 */
export function knownClients(people: Person[], cards: BoardCard[]): Person[] {
  const out = new Map<string, Person>();
  for (const p of people) {
    if (p.role === "client") out.set(nameKey(p.name), p);
  }
  for (const c of cards) {
    const name = c.ticket.client_name;
    if (name && !out.has(nameKey(name))) {
      out.set(nameKey(name), { person_ref: c.ticket.client_ref, name, phone: null, role: "client" });
    }
  }
  return [...out.values()].sort((a, b) => a.name.localeCompare(b.name));
}

/** The known client with this name, if there is one. */
export function findClient(name: string, clients: Person[]): Person | undefined {
  const key = nameKey(name);
  return key ? clients.find((p) => nameKey(p.name) === key) : undefined;
}

/**
 * Which choice the confirm card opens on. A memo about a client with no open
 * ticket opens on New ticket for that client rather than on some other
 * client's ticket that only matched the caregiver's name.
 */
export function defaultTarget(draft: MemoDraft, cards: BoardCard[]): string {
  if (draft.client_name && !hasOpenTicket(draft.client_name, cards)) return "new";
  return draft.ticket_matches[0] ? String(draft.ticket_matches[0].ticket_id) : "new";
}

/** The title a new ticket starts with, from the client's name. */
export function titleFor(client: string): string {
  const c = client.trim();
  return c ? `${c}: ` : "";
}
