import { describe, expect, it } from "vitest";
import { defaultTarget, findClient, hasOpenTicket, knownClients, nameKey, titleFor } from "./clients";
import type { BoardCard, MemoDraft, Person, Ticket } from "./types";

const card = (id: number, client: string | null): BoardCard => ({
  ticket: {
    id,
    title: `Call-off: ${client ?? "no client"}`,
    ticket_type: "call_off",
    client_ref: client ? `C${id}` : null,
    client_name: client,
  } as Ticket,
  column: "working",
  last_event: null,
  next_step: null,
});

const draft = (over: Partial<MemoDraft>): MemoDraft => ({
  transcript: "",
  kind: "call_in",
  outcome: null,
  contact_name: null,
  contact_ref: null,
  phone: null,
  client_name: null,
  client_ref: null,
  client_is_new: false,
  at: null,
  follow_up_at: null,
  note: null,
  next_step: null,
  ticket_matches: [],
  filled_by: "keywords",
  warning: null,
  ...over,
});

const cards = [card(4, "Ruth Alder"), card(6, "Joan Pike")];

describe("new clients from a memo", () => {
  it("opens on a new ticket when the client has no open ticket", () => {
    const d = draft({
      client_name: "Henry Vasquez",
      client_is_new: true,
      ticket_matches: [{ ticket_id: 6, title: "Call-off: Joan Pike", score: 0.9, reason: "Dana is on the call list" }],
    });
    expect(defaultTarget(d, cards)).toBe("new");
  });

  it("opens on the client's own ticket when there is one", () => {
    const d = draft({
      client_name: "Mrs. Alder",
      ticket_matches: [{ ticket_id: 4, title: "Call-off: Ruth Alder", score: 1.9, reason: "client Ruth Alder" }],
    });
    expect(hasOpenTicket("Mrs. Alder", cards)).toBe(true);
    expect(defaultTarget(d, cards)).toBe("4");
  });

  it("keeps the best match when the memo names no client", () => {
    const d = draft({ ticket_matches: [{ ticket_id: 6, title: "x", score: 1, reason: "y" }] });
    expect(defaultTarget(d, cards)).toBe("6");
    expect(defaultTarget(draft({}), cards)).toBe("new");
  });

  it("suggests clients from the client list and open tickets, once each", () => {
    const people: Person[] = [
      { person_ref: "W1", name: "Henry Vasquez", phone: null, role: "client" },
      { person_ref: "W2", name: "Ruth Alder", phone: null, role: "client" },
      { person_ref: "G1", name: "Dana Pruitt", phone: null, role: "caregiver" },
    ];
    const list = knownClients(people, cards);
    expect(list.map((p) => p.name)).toEqual(["Henry Vasquez", "Joan Pike", "Ruth Alder"]);
    expect(findClient("henry  vasquez", list)?.person_ref).toBe("W1");
    expect(findClient("Pat New", list)).toBeUndefined();
    // Without a client list, open tickets still give suggestions.
    expect(knownClients([], cards).length).toBe(2);
  });

  it("names and titles", () => {
    expect(nameKey("Mrs. O'Neil-Smith")).toBe("o'neil smith");
    expect(titleFor(" Henry Vasquez ")).toBe("Henry Vasquez: ");
    expect(titleFor("")).toBe("");
  });
});
