<script lang="ts">
  import type { Api } from "../lib/api";
  import { errorText } from "../lib/api";
  import { defaultTarget, findClient, hasOpenTicket, knownClients, titleFor } from "../lib/clients";
  import { fromLocalInput, KIND_LABEL, OUTCOME_LABEL, toLocalInput } from "../lib/format";
  import type { BoardCard, EventKind, EventSource, MemoDraft, Outcome, Person } from "../lib/types";
  import Icon from "./Icon.svelte";

  let {
    api,
    draft,
    cards,
    source = "voice",
    onclose,
    onsaved,
  }: {
    api: Api;
    draft: MemoDraft;
    cards: BoardCard[];
    source?: EventSource;
    onclose: () => void;
    onsaved: (message: string, ticketId: number) => void;
  } = $props();

  // The card is a fresh form for each draft (the parent remounts it).
  // svelte-ignore state_referenced_locally
  const d = $state.snapshot(draft) as MemoDraft;
  // svelte-ignore state_referenced_locally
  let target = $state<string>(defaultTarget(d, cards));
  let otherId = $state("");
  let client = $state(d.client_name ?? "");
  let newTitle = $state(titleFor(d.client_name ?? ""));
  // The title follows the client's name until you edit the title yourself.
  let autoTitle = titleFor(d.client_name ?? "");
  let people = $state<Person[]>([]);
  $effect(() => {
    api.listPeople().then((p) => (people = p)).catch(() => (people = []));
  });
  const clients = $derived(knownClients(people, cards));
  const knownClient = $derived(findClient(client, clients));
  const clientIsNew = $derived(client.trim() !== "" && !knownClient);
  // svelte-ignore state_referenced_locally
  const memoClientHasTicket = !!d.client_name && hasOpenTicket(d.client_name, cards);

  function onClientInput() {
    if (newTitle === autoTitle) {
      autoTitle = titleFor(client);
      newTitle = autoTitle;
    }
  }
  let kind = $state<EventKind>(d.kind ?? "note");
  let outcome = $state<Outcome | "">(d.outcome ?? "");
  let who = $state(d.contact_name ?? "");
  let when = $state(toLocalInput(d.at ?? new Date().toISOString()));
  let note = $state(d.note ?? "");
  let nextStep = $state(d.next_step ?? "");
  let followUp = $state(toLocalInput(d.follow_up_at));
  let error = $state("");
  let saving = $state(false);

  const matchIds = new Set(d.ticket_matches.map((m) => m.ticket_id));
  const others = $derived(cards.filter((c) => !matchIds.has(c.ticket.id)));
  const isCall = $derived(kind === "call_out" || kind === "call_in");

  async function save() {
    if (saving) return;
    error = "";
    saving = true;
    try {
      let ticketId: number;
      let title: string;
      if (target === "new") {
        const t = newTitle.trim();
        if (!t) throw new Error("Give the new ticket a title.");
        const name = client.trim();
        const created = await api.createTicket({
          title: t,
          ticket_type: "other",
          client_ref: knownClient?.person_ref ?? (name === d.client_name ? d.client_ref : null),
          client_name: name || null,
          shift_ref: null,
          shift_start: null,
          priority: 0,
          candidates: [],
        });
        ticketId = created.id;
        title = created.title;
      } else {
        ticketId = Number(target === "other" ? otherId : target);
        if (!ticketId) throw new Error("Pick a ticket.");
        title =
          cards.find((c) => c.ticket.id === ticketId)?.ticket.title ??
          d.ticket_matches.find((m) => m.ticket_id === ticketId)?.title ??
          "the ticket";
      }
      await api.logEvent({
        ticket_id: ticketId,
        at: fromLocalInput(when),
        kind,
        contact_ref: who === d.contact_name ? d.contact_ref : null,
        contact_name: who.trim() || null,
        phone: who === d.contact_name ? d.phone : null,
        outcome: isCall && outcome ? outcome : null,
        note: note.trim() || null,
        source,
        transcript: d.transcript,
        follow_up_at: fromLocalInput(followUp),
        next_step: nextStep.trim() || null,
      });
      onsaved(`Logged on ${title}`, ticketId);
    } catch (e) {
      error = errorText(e);
    } finally {
      saving = false;
    }
  }

  function onkeydown(e: KeyboardEvent) {
    if (e.key === "Escape") {
      e.preventDefault();
      onclose();
    } else if (e.key === "Enter" && !e.shiftKey && (e.target as HTMLElement).tagName !== "TEXTAREA") {
      e.preventDefault();
      save();
    }
  }
</script>

<svelte:window {onkeydown} />

<div class="scrim"></div>
<div class="modal confirm" role="dialog" aria-modal="true" aria-labelledby="confirm-title">
  <header>
    <span class="mic"><Icon name={source === "voice" ? "mic" : "keyboard"} size={15} /></span>
    <h2 id="confirm-title">Log this?</h2>
    <span class="filled">{d.filled_by === "ollama" ? "Filled in by local AI" : "Filled in by keyword reader"}</span>
  </header>

  <div class="body">
    <blockquote>“{d.transcript}”</blockquote>
    {#if d.warning}
      <p class="warn"><Icon name="alert" size={14} /> {d.warning}</p>
    {/if}

    <fieldset>
      <legend class="section-title">Ticket</legend>
      {#each d.ticket_matches as m, i (m.ticket_id)}
        <label class="option" class:picked={target === String(m.ticket_id)}>
          <input type="radio" name="target" value={String(m.ticket_id)} bind:group={target} />
          <span class="opt-text">
            <strong>{m.title}</strong>
            <small>{i === 0 ? "Best match: " : ""}{m.reason}</small>
          </span>
        </label>
      {/each}
      {#if others.length}
        <label class="option" class:picked={target === "other"}>
          <input type="radio" name="target" value="other" bind:group={target} />
          <span class="opt-text">
            <strong>Another open ticket</strong>
            {#if target === "other"}
              <select bind:value={otherId}>
                <option value="">Pick one</option>
                {#each others as c (c.ticket.id)}
                  <option value={String(c.ticket.id)}>{c.ticket.title}</option>
                {/each}
              </select>
            {/if}
          </span>
        </label>
      {/if}
      <label class="option" class:picked={target === "new"}>
        <input type="radio" name="target" value="new" bind:group={target} />
        <span class="opt-text">
          <strong>
            {d.client_name && !memoClientHasTicket ? `New ticket for ${d.client_name}` : "New ticket"}
          </strong>
          {#if d.client_name && !memoClientHasTicket && target !== "new"}
            <small>{d.client_name} has no open ticket</small>
          {/if}
          {#if target === "new"}
            <span class="client-row">
              <input
                type="text"
                list="known-clients"
                bind:value={client}
                oninput={onClientInput}
                placeholder="Client's name"
                aria-label="Client"
              />
              {#if clientIsNew}<span class="tag">New client</span>{/if}
            </span>
            <datalist id="known-clients">
              {#each clients as p (p.name)}<option value={p.name}></option>{/each}
            </datalist>
            <input type="text" bind:value={newTitle} placeholder="Title" aria-label="Title" />
          {/if}
        </span>
      </label>
    </fieldset>

    <div class="grid-3">
      <label class="field">
        <span>What</span>
        <select bind:value={kind}>
          {#each Object.entries(KIND_LABEL) as [key, label] (key)}
            <option value={key}>{label}</option>
          {/each}
        </select>
      </label>
      <label class="field">
        <span>Who</span>
        <input type="text" bind:value={who} />
      </label>
      {#if isCall}
        <label class="field">
          <span>Outcome</span>
          <select bind:value={outcome}>
            <option value="">None</option>
            {#each Object.entries(OUTCOME_LABEL) as [key, label] (key)}
              <option value={key}>{label}</option>
            {/each}
          </select>
        </label>
      {/if}
    </div>
    <div class="grid-2">
      <label class="field">
        <span>When</span>
        <input type="datetime-local" bind:value={when} />
      </label>
      <label class="field">
        <span>Follow up (optional)</span>
        <input type="datetime-local" bind:value={followUp} />
      </label>
    </div>
    <label class="field">
      <span>Note</span>
      <input type="text" bind:value={note} />
    </label>
    <label class="field">
      <span>Next step</span>
      <input type="text" bind:value={nextStep} placeholder="Leave empty to let the rules pick" />
    </label>
    {#if error}<p class="error">{error}</p>{/if}
  </div>

  <footer>
    <span class="keys"><kbd>Enter</kbd> save <kbd>Esc</kbd> discard</span>
    <span class="spacer"></span>
    <button class="btn ghost" onclick={onclose}>Discard</button>
    <button class="btn primary" onclick={save} disabled={saving}>Save to ticket</button>
  </footer>
</div>

<style>
  .confirm {
    width: min(620px, calc(100vw - 48px));
  }
  .mic {
    display: grid;
    place-items: center;
    width: 28px;
    height: 28px;
    border-radius: 50%;
    background: var(--teal-soft);
    color: var(--teal);
  }
  .filled {
    font-size: 12px;
    color: var(--ink-3);
  }
  blockquote {
    margin: 0;
    padding: 10px 12px;
    border-radius: var(--radius-sm);
    background: var(--surface-2);
    border: 1px solid var(--line);
    color: var(--ink-2);
    font-size: 14px;
  }
  .warn {
    display: flex;
    gap: 6px;
    align-items: center;
    color: var(--amber);
    font-size: 13px;
  }
  fieldset {
    border: 0;
    margin: 0;
    padding: 0;
    display: flex;
    flex-direction: column;
    gap: 6px;
  }
  legend {
    padding: 0;
    margin-bottom: 6px;
  }
  .option {
    display: flex;
    gap: 10px;
    align-items: flex-start;
    padding: 8px 10px;
    border: 1px solid var(--line);
    border-radius: var(--radius-sm);
    cursor: pointer;
  }
  .option.picked {
    border-color: var(--teal-2);
    background: #f4f9f8;
  }
  .option input[type="radio"] {
    margin: 3px 0 0;
    accent-color: var(--teal);
  }
  .opt-text {
    flex: 1;
    display: flex;
    flex-direction: column;
    gap: 4px;
  }
  .opt-text strong {
    font-weight: 600;
  }
  .opt-text small {
    color: var(--ink-3);
    font-size: 12.5px;
  }
  .client-row {
    display: flex;
    align-items: center;
    gap: 8px;
  }
  .client-row input {
    flex: 1;
  }
  .tag {
    flex: none;
    padding: 2px 8px;
    border-radius: 999px;
    background: var(--teal-soft);
    color: var(--teal);
    font-size: 12px;
    font-weight: 500;
  }
  .keys {
    font-size: 12px;
    color: var(--ink-3);
    display: flex;
    align-items: center;
    gap: 4px;
  }
  .keys kbd:last-of-type {
    margin-left: 8px;
  }
  .error {
    color: var(--red);
  }
</style>
