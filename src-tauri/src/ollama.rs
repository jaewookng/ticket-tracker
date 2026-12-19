//! Asks the local Ollama model to fill in a memo's fields. Only localhost is
//! ever contacted.

use std::time::Duration;

use chrono::{DateTime, Local, NaiveTime, TimeZone, Utc};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::matching::{best_person, Person};
use crate::memo::MemoDraft;
use crate::models::{EventKind, Outcome};
use crate::settings::{ensure_localhost, Settings};

/// What the model is asked to return.
#[derive(Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct ModelFields {
    pub action: Option<String>,
    pub outcome: Option<String>,
    pub person: Option<String>,
    pub client: Option<String>,
    pub time: Option<String>,
    pub follow_up_time: Option<String>,
    pub note: Option<String>,
    pub next_step: Option<String>,
}

const SYSTEM_PROMPT: &str = "You fill in a log entry for a home care scheduler from a short memo or call transcript. \
Reply with JSON only. Use null for anything the text does not say. Never invent names or times. \
action is one of: call_out, call_in, text_out, text_in, voicemail_left, shift_change, email, note. \
outcome is one of: reached_yes, reached_no, voicemail, no_answer, will_call_back, wrong_number, or null. \
person is who the scheduler spoke to or tried to reach. client is the client the shift is for. \
time and follow_up_time are 24-hour HH:MM, today. note is one short sentence. next_step is one short instruction.";

fn schema() -> Value {
    let nullable = |t: &str| json!({ "type": [t, "null"] });
    json!({
        "type": "object",
        "properties": {
            "action": { "type": ["string", "null"], "enum": ["call_out","call_in","text_out","text_in","voicemail_left","shift_change","email","note", null] },
            "outcome": { "type": ["string", "null"], "enum": ["reached_yes","reached_no","voicemail","no_answer","will_call_back","wrong_number", null] },
            "person": nullable("string"),
            "client": nullable("string"),
            "time": nullable("string"),
            "follow_up_time": nullable("string"),
            "note": nullable("string"),
            "next_step": nullable("string")
        },
        "required": ["action","outcome","person","client","time","follow_up_time","note","next_step"]
    })
}

/// Tokens of context the model is loaded with. The WellSky ingestion tool
/// loads the same model with the same size, so Ollama keeps one copy loaded
/// instead of reloading it each time you switch between the two apps.
pub const CONTEXT_TOKENS: u32 = 32768;

/// Builds the request body. Known names go in as hints so the model spells
/// them the way WellSky does.
///
/// `think` is off: a thinking model such as qwen3 otherwise reasons for
/// minutes before answering and the request times out.
pub fn request_body(model: &str, transcript: &str, people: &[Person]) -> Value {
    let mut hints: Vec<&str> = people.iter().map(|p| p.name.as_str()).collect();
    hints.sort_unstable();
    hints.dedup();
    hints.truncate(200);
    let user = if hints.is_empty() {
        format!("Memo: {transcript}")
    } else {
        format!("Known names: {}\n\nMemo: {transcript}", hints.join(", "))
    };
    json!({
        "model": model,
        "stream": false,
        "think": false,
        "format": schema(),
        "options": { "temperature": 0, "num_ctx": CONTEXT_TOKENS },
        "messages": [
            { "role": "system", "content": SYSTEM_PROMPT },
            { "role": "user", "content": user }
        ]
    })
}

/// Pulls the fields out of Ollama's /api/chat reply.
pub fn parse_reply(reply: &Value) -> Result<ModelFields, String> {
    let content = reply
        .pointer("/message/content")
        .and_then(Value::as_str)
        .ok_or("Ollama's reply had no message.")?;
    serde_json::from_str(content)
        .map_err(|e| format!("Ollama's reply wasn't the expected JSON: {e}"))
}

fn clean(s: Option<String>) -> Option<String> {
    s.map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("null"))
}

fn hhmm_today<Tz: TimeZone>(text: &str, now: &DateTime<Tz>) -> Option<DateTime<Utc>> {
    let t = NaiveTime::parse_from_str(text.trim(), "%H:%M").ok()?;
    now.timezone()
        .from_local_datetime(&now.date_naive().and_time(t))
        .earliest()
        .map(|d| d.with_timezone(&Utc))
}

/// Lays the model's answer over the keyword draft. The model wins where it
/// gave a value; names are snapped to known people.
pub fn merge<Tz: TimeZone>(
    mut draft: MemoDraft,
    fields: ModelFields,
    now: &DateTime<Tz>,
    people: &[Person],
) -> MemoDraft {
    if let Some(kind) = clean(fields.action).and_then(|a| EventKind::parse(&a)) {
        draft.kind = Some(kind);
    }
    if let Some(outcome) = clean(fields.outcome).and_then(|o| Outcome::parse(&o)) {
        draft.outcome = Some(outcome);
    }
    if let Some(person) = clean(fields.person) {
        match best_person(&person, people) {
            Some((p, _)) => {
                draft.contact_name = Some(p.name.clone());
                draft.contact_ref = p.person_ref.clone();
                draft.phone = p.phone.clone().or(draft.phone);
            }
            None => {
                draft.contact_name = Some(person);
                draft.contact_ref = None;
            }
        }
    }
    if let Some(client) = clean(fields.client) {
        match best_person(&client, people) {
            Some((p, _)) => {
                draft.client_name = Some(p.name.clone());
                draft.client_ref = p.person_ref.clone();
                draft.client_is_new = false;
            }
            None => {
                draft.client_name = Some(client);
                draft.client_ref = None;
                draft.client_is_new = true;
            }
        }
    }
    if let Some(at) = clean(fields.time).and_then(|t| hhmm_today(&t, now)) {
        draft.at = Some(at);
    }
    if let Some(at) = clean(fields.follow_up_time).and_then(|t| hhmm_today(&t, now)) {
        draft.follow_up_at = Some(at);
    }
    if let Some(note) = clean(fields.note) {
        draft.note = Some(note);
    }
    if let Some(step) = clean(fields.next_step) {
        draft.next_step = Some(step);
    }
    draft.filled_by = "ollama".into();
    draft
}

/// Calls Ollama and merges its answer. On any failure the keyword draft is
/// returned with a warning, so a memo is never lost.
pub fn fill(draft: MemoDraft, settings: &Settings, people: &[Person]) -> MemoDraft {
    match ask(settings, &draft.transcript, people) {
        Ok(fields) => merge(draft, fields, &Local::now(), people),
        Err(warning) => MemoDraft {
            warning: Some(warning),
            ..draft
        },
    }
}

fn ask(settings: &Settings, transcript: &str, people: &[Person]) -> Result<ModelFields, String> {
    let base = ensure_localhost(&settings.ollama_url)?;
    let url = base
        .join("api/chat")
        .map_err(|_| "The Ollama address isn't valid.".to_owned())?;
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(60)))
        .proxy(None)
        .build()
        .into();
    let body = request_body(&settings.ollama_model, transcript, people);
    let reply: Value = agent
        .post(url.as_str())
        .send_json(&body)
        .map_err(|e| format!("Couldn't reach Ollama on this laptop ({e}). I filled the fields from keywords instead."))?
        .body_mut()
        .read_json()
        .map_err(|e| format!("Ollama's reply couldn't be read ({e})."))?;
    parse_reply(&reply)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::matching::Role;
    use chrono::FixedOffset;

    fn now() -> DateTime<FixedOffset> {
        FixedOffset::west_opt(6 * 3600)
            .unwrap()
            .with_ymd_and_hms(2026, 12, 16, 15, 0, 0)
            .unwrap()
    }

    fn people() -> Vec<Person> {
        vec![Person {
            person_ref: Some("CG7".into()),
            name: "Dana Pruitt".into(),
            phone: Some("555-0100".into()),
            role: Role::Caregiver,
        }]
    }

    #[test]
    fn request_includes_name_hints_and_schema() {
        let body = request_body("qwen3:4b", "called dana", &people());
        assert_eq!(body["stream"], false);
        assert_eq!(body["think"], false);
        assert_eq!(body["options"]["num_ctx"], CONTEXT_TOKENS);
        assert!(body["messages"][1]["content"]
            .as_str()
            .unwrap()
            .contains("Dana Pruitt"));
        assert_eq!(body["format"]["type"], "object");
    }

    #[test]
    fn parses_and_merges_a_reply() {
        let reply = json!({
            "message": { "role": "assistant", "content": r#"{"action":"call_out","outcome":"voicemail","person":"Dana Pruit","client":null,"time":"14:15","follow_up_time":null,"note":"Left voicemail about Thursday","next_step":"Text Dana"}"# }
        });
        let fields = parse_reply(&reply).unwrap();
        let draft = MemoDraft {
            transcript: "called dana".into(),
            ..MemoDraft::default()
        };
        let d = merge(draft, fields, &now(), &people());
        assert_eq!(d.kind, Some(EventKind::CallOut));
        assert_eq!(d.outcome, Some(Outcome::Voicemail));
        assert_eq!(d.contact_name.as_deref(), Some("Dana Pruitt"));
        assert_eq!(d.contact_ref.as_deref(), Some("CG7"));
        assert_eq!(d.phone.as_deref(), Some("555-0100"));
        assert_eq!(d.at.unwrap().to_rfc3339(), "2026-12-16T20:15:00+00:00");
        assert_eq!(d.filled_by, "ollama");
    }

    #[test]
    fn bad_values_are_ignored() {
        let fields = ModelFields {
            action: Some("dance".into()),
            time: Some("quarter past".into()),
            person: Some("null".into()),
            ..ModelFields::default()
        };
        let draft = MemoDraft {
            kind: Some(EventKind::Note),
            ..MemoDraft::default()
        };
        let d = merge(draft, fields, &now(), &people());
        assert_eq!(d.kind, Some(EventKind::Note));
        assert!(d.at.is_none());
        assert!(d.contact_name.is_none());
    }

    #[test]
    fn a_client_the_model_names_but_nobody_knows_is_new() {
        let fields = ModelFields {
            client: Some("Henry Vasquez".into()),
            ..ModelFields::default()
        };
        let d = merge(MemoDraft::default(), fields, &now(), &people());
        assert_eq!(d.client_name.as_deref(), Some("Henry Vasquez"));
        assert!(d.client_is_new);
        assert_eq!(d.client_ref, None);
    }

    #[test]
    fn remote_ollama_is_refused() {
        let s = Settings {
            ollama_url: "http://203.0.113.5:11434".into(),
            ..Settings::default()
        };
        let d = fill(MemoDraft::default(), &s, &[]);
        assert!(d.warning.unwrap().contains("this laptop"));
    }
}
