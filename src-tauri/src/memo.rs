//! Turns a spoken or typed memo into a log entry draft.
//!
//! A simple keyword reader always runs, so the app works without Ollama.
//! When Ollama is on, its answer fills in anything the keyword reader
//! missed or got less precisely.

use chrono::{DateTime, Local, NaiveTime, TimeZone, Utc};
use once_cell::sync::Lazy;
use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::matching::{best_person, people_in_text, Person, Role, TicketMatch};
use crate::models::{EventKind, Outcome};

/// A log entry waiting for your check on the confirm card.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct MemoDraft {
    pub transcript: String,
    pub kind: Option<EventKind>,
    pub outcome: Option<Outcome>,
    pub contact_name: Option<String>,
    pub contact_ref: Option<String>,
    pub phone: Option<String>,
    pub client_name: Option<String>,
    /// The client's id in your client list (WellSky), when the name matched one.
    pub client_ref: Option<String>,
    /// True when the memo names a client who is on no open ticket and not in
    /// your client list, so the confirm card offers a new ticket for them.
    pub client_is_new: bool,
    /// When it happened, if a time was said.
    pub at: Option<DateTime<Utc>>,
    pub follow_up_at: Option<DateTime<Utc>>,
    pub note: Option<String>,
    pub next_step: Option<String>,
    pub ticket_matches: Vec<TicketMatch>,
    /// Where the fields came from: "keywords" or "ollama".
    pub filled_by: String,
    /// Set when Ollama was on but couldn't be reached.
    pub warning: Option<String>,
}

static TIME_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)\b(at|around|by|before|after)\s+(\d{1,2})(?::(\d{2}))?\s*(a\.?m\.?|p\.?m\.?)?")
        .expect("valid regex")
});
static NEXT_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)\b(?:try|call|text)\s+([a-z][a-z'\-]+(?:\s+[a-z][a-z'\-]+)?)\s+next\b|\bnext\s*(?:step)?[,:]?\s+(.+)$")
        .expect("valid regex")
});

fn has_any(text: &str, words: &[&str]) -> bool {
    words.iter().any(|w| text.contains(w))
}

/// Reads the action and outcome from plain words.
pub fn classify(text: &str) -> (Option<EventKind>, Option<Outcome>) {
    let t = format!(" {} ", text.to_lowercase());
    let shift_change = has_any(
        &t,
        &[
            "moved ",
            "swapped",
            "shift change",
            "reassigned",
            "covered by",
            "switched ",
            "changed the shift",
            "moved the shift",
        ],
    );
    let voicemail = has_any(
        &t,
        &[
            "voicemail",
            "voice mail",
            " vm ",
            "left a message",
            "left message",
        ],
    );
    let texted = has_any(&t, &[" texted ", " text ", " sms ", " messaged "]);
    let incoming = has_any(
        &t,
        &[
            " called me",
            " called in",
            " texted me",
            " texted back",
            " got a text",
            " got a call",
            " returned my call",
            " called back",
        ],
    );
    let called = has_any(
        &t,
        &[" called ", " phoned ", " rang ", " spoke ", " talked "],
    );
    let emailed = has_any(&t, &[" emailed ", " email "]);

    let outcome = if voicemail {
        Some(Outcome::Voicemail)
    } else if has_any(
        &t,
        &[
            "no answer",
            "didn't answer",
            "did not answer",
            "didn't pick up",
            "no pickup",
        ],
    ) {
        Some(Outcome::NoAnswer)
    } else if has_any(&t, &["wrong number", "number is wrong", "disconnected"]) {
        Some(Outcome::WrongNumber)
    } else if has_any(
        &t,
        &[
            "call me back",
            "will call back",
            "call back later",
            "calling back",
            "get back to me",
        ],
    ) {
        Some(Outcome::WillCallBack)
    } else if has_any(
        &t,
        &[
            "said no",
            "can't take",
            "cannot take",
            "can't do",
            "declined",
            "not available",
            "unavailable",
            "can't make",
            "turned it down",
            "passed on",
        ],
    ) {
        Some(Outcome::ReachedNo)
    } else if has_any(
        &t,
        &[
            "said yes",
            "can take",
            "will take",
            "accepted",
            "agreed",
            "she's in",
            "he's in",
            "they're in",
            "confirmed",
            "can do it",
            "will cover",
            "can cover",
        ],
    ) {
        Some(Outcome::ReachedYes)
    } else {
        None
    };

    let kind = if shift_change {
        Some(EventKind::ShiftChange)
    } else if voicemail && !texted {
        Some(EventKind::CallOut)
    } else if incoming && texted {
        Some(EventKind::TextIn)
    } else if incoming {
        Some(EventKind::CallIn)
    } else if texted {
        Some(EventKind::TextOut)
    } else if called || outcome.is_some() {
        Some(EventKind::CallOut)
    } else if emailed {
        Some(EventKind::Email)
    } else {
        Some(EventKind::Note)
    };
    (kind, outcome)
}

/// Finds "at 2:15" style times. Office hours are assumed when no AM or PM is
/// said, so "at 2" means 2 PM and "at 9" means 9 AM.
pub fn spoken_times<Tz: TimeZone>(text: &str, now: &DateTime<Tz>) -> Vec<(String, DateTime<Utc>)> {
    let mut out = Vec::new();
    for cap in TIME_RE.captures_iter(text) {
        let word = cap[1].to_lowercase();
        let Ok(mut hour) = cap[2].parse::<u32>() else {
            continue;
        };
        let minute = cap
            .get(3)
            .and_then(|m| m.as_str().parse::<u32>().ok())
            .unwrap_or(0);
        let meridiem = cap.get(4).map(|m| m.as_str().to_lowercase());
        if hour > 23 || minute > 59 {
            continue;
        }
        match meridiem.as_deref().map(|m| m.starts_with('p')) {
            Some(true) if hour < 12 => hour += 12,
            Some(false) if hour == 12 => hour = 0,
            None if (1..=7).contains(&hour) => hour += 12,
            _ => {}
        }
        let Some(time) = NaiveTime::from_hms_opt(hour, minute, 0) else {
            continue;
        };
        let date = now.date_naive();
        let Some(local) = now
            .timezone()
            .from_local_datetime(&date.and_time(time))
            .earliest()
        else {
            continue;
        };
        out.push((word, local.with_timezone(&Utc)));
    }
    out
}

/// Reads a memo with keywords only. `now` sets the day for spoken times.
pub fn parse_with_keywords<Tz: TimeZone>(
    transcript: &str,
    now: &DateTime<Tz>,
    people: &[Person],
) -> MemoDraft {
    let text = transcript.trim();
    let (kind, outcome) = classify(text);
    let mut draft = MemoDraft {
        transcript: text.to_owned(),
        kind,
        outcome,
        filled_by: "keywords".into(),
        ..MemoDraft::default()
    };

    let found = people_in_text(text, people);
    if let Some((p, _)) = found.iter().find(|(p, _)| p.role != Role::Client) {
        draft.contact_name = Some(p.name.clone());
        draft.contact_ref = p.person_ref.clone();
        draft.phone = p.phone.clone();
    }
    if let Some((p, _)) = found.iter().find(|(p, _)| p.role == Role::Client) {
        draft.client_name = Some(p.name.clone());
        draft.client_ref = p.person_ref.clone();
        if draft.contact_name.is_none()
            && matches!(draft.kind, Some(EventKind::CallIn | EventKind::TextIn))
        {
            draft.contact_name = Some(p.name.clone());
            draft.contact_ref = p.person_ref.clone();
        }
    }
    // With no list to match against, take the word after "called/texted".
    if draft.contact_name.is_none() {
        static WHO_RE: Lazy<Regex> = Lazy::new(|| {
            Regex::new(r"\b(?:[Cc]alled|[Tt]exted|[Ss]poke (?:to|with)|[Tt]alked to|[Ee]mailed)\s+([A-Z][a-z'\-]+(?:\s+[A-Z][a-z'\-]+)?)")
                .expect("valid regex")
        });
        if let Some(cap) = WHO_RE.captures(text) {
            draft.contact_name = Some(cap[1].to_owned());
        }
    }

    // A client the app doesn't know yet: "for Ruth Alder", "Mrs. Alder's shift".
    if draft.client_name.is_none() {
        if let Some(name) = unknown_client(text, draft.contact_name.as_deref()) {
            draft.client_name = Some(name);
            draft.client_is_new = true;
        }
    }

    for (word, at) in spoken_times(text, now) {
        match word.as_str() {
            "at" | "around" if draft.at.is_none() => draft.at = Some(at),
            "by" | "before" | "after" => draft.follow_up_at = Some(at),
            _ => {}
        }
    }
    // "will call back at 4" is a follow-up time, not when the call happened.
    if draft.outcome == Some(Outcome::WillCallBack) && draft.follow_up_at.is_none() {
        let lower = text.to_lowercase();
        if let Some(pos) = lower.find("back") {
            if let Some((_, at)) = spoken_times(&text[pos..], now).into_iter().next() {
                draft.follow_up_at = Some(at);
                if draft.at == Some(at) {
                    draft.at = None;
                }
            }
        }
    }

    if let Some(cap) = NEXT_RE.captures(text) {
        if let Some(name) = cap.get(1) {
            let name = name.as_str();
            let name =
                best_person(name, people).map_or_else(|| name.to_owned(), |(p, _)| p.name.clone());
            draft.next_step = Some(format!("Call {name}"));
        } else if let Some(rest) = cap.get(2) {
            draft.next_step = Some(capitalize(rest.as_str().trim_end_matches('.')));
        }
    }

    draft.note = Some(text.to_owned()).filter(|t| !t.is_empty());
    draft
}

/// Words that look like names in a memo but never are.
const NOT_NAMES: &[&str] = &[
    "monday",
    "tuesday",
    "wednesday",
    "thursday",
    "friday",
    "saturday",
    "sunday",
    "today",
    "tomorrow",
    "tonight",
    "morning",
    "afternoon",
    "evening",
    "january",
    "february",
    "march",
    "april",
    "may",
    "june",
    "july",
    "august",
    "september",
    "october",
    "november",
    "december",
    "christmas",
    "the",
    "her",
    "his",
    "their",
    "next",
    "this",
    "that",
    "am",
    "pm",
    "i",
];

/// Picks out a client's name from how memos usually mention one, for a
/// client who is on no open ticket and not in the client list.
pub fn unknown_client(text: &str, contact: Option<&str>) -> Option<String> {
    static FOR_RE: Lazy<Regex> = Lazy::new(|| {
        Regex::new(r"\b(?:for|[Cc]lient|[Nn]ew client)\s+((?:Mrs?\.?|Ms\.?|Miss|Mr\.?)\s+)?([A-Z][a-z'\-]+(?:\s+[A-Z][a-z'\-]+)?)")
            .expect("valid regex")
    });
    static OWNER_RE: Lazy<Regex> = Lazy::new(|| {
        Regex::new(r"\b((?:Mrs?\.?|Ms\.?|Miss|Mr\.?)\s+)?([A-Z][a-z'\-]+(?:\s+[A-Z][a-z'\-]+)?)'s\s+(?:[A-Za-z]+\s+)?(?:shift|shifts|visit|visits|care|schedule|case|hours|house|home|daughter|son|family|wife|husband)\b")
            .expect("valid regex")
    });
    let contact = contact.map(crate::rules::normalize_name);
    for re in [&*OWNER_RE, &*FOR_RE] {
        for cap in re.captures_iter(text) {
            let words: Vec<&str> = cap[2]
                .split_whitespace()
                .take_while(|w| !NOT_NAMES.contains(&w.to_lowercase().as_str()))
                .collect();
            if words.is_empty() {
                continue;
            }
            let name = match cap.get(1) {
                Some(title) => format!("{} {}", title.as_str().trim(), words.join(" ")),
                None => words.join(" "),
            };
            if contact.as_deref() == Some(crate::rules::normalize_name(&name).as_str()) {
                continue;
            }
            return Some(name);
        }
    }
    None
}

fn capitalize(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(first) => first.to_uppercase().chain(c).collect(),
        None => String::new(),
    }
}

/// Reads a memo with keywords using the laptop's local time.
pub fn parse_local(transcript: &str, people: &[Person]) -> MemoDraft {
    parse_with_keywords(transcript, &Local::now(), people)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::FixedOffset;

    fn central_now() -> DateTime<FixedOffset> {
        FixedOffset::west_opt(6 * 3600)
            .unwrap()
            .with_ymd_and_hms(2026, 12, 16, 15, 0, 0)
            .unwrap()
    }

    fn people() -> Vec<Person> {
        let p = |n: &str, r| Person {
            person_ref: Some(format!("ref-{n}")),
            name: n.into(),
            phone: None,
            role: r,
        };
        vec![
            p("Dana Pruitt", Role::Caregiver),
            p("Omar Fields", Role::Caregiver),
            p("Ruth Alder", Role::Client),
        ]
    }

    #[test]
    fn reads_the_design_doc_example() {
        let d = parse_with_keywords(
            "Called Dana Pruitt at 2:15 about Mrs. Alder's Thursday shift, left voicemail, try Omar next.",
            &central_now(),
            &people(),
        );
        assert_eq!(d.kind, Some(EventKind::CallOut));
        assert_eq!(d.outcome, Some(Outcome::Voicemail));
        assert_eq!(d.contact_name.as_deref(), Some("Dana Pruitt"));
        assert_eq!(d.contact_ref.as_deref(), Some("ref-Dana Pruitt"));
        assert_eq!(d.client_name.as_deref(), Some("Ruth Alder"));
        // 2:15 PM Central is 20:15 UTC.
        assert_eq!(d.at.unwrap().to_rfc3339(), "2026-12-16T20:15:00+00:00");
        assert_eq!(d.next_step.as_deref(), Some("Call Omar Fields"));
    }

    #[test]
    fn classifies_common_memos() {
        let cases = [
            (
                "Texted Omar asking about Thursday",
                Some(EventKind::TextOut),
                None,
            ),
            (
                "Omar texted back, he can take it",
                Some(EventKind::TextIn),
                Some(Outcome::ReachedYes),
            ),
            (
                "Called Dana, no answer",
                Some(EventKind::CallOut),
                Some(Outcome::NoAnswer),
            ),
            (
                "Spoke to Dana, she can't take Thursday",
                Some(EventKind::CallOut),
                Some(Outcome::ReachedNo),
            ),
            (
                "Moved Mrs. Alder's Thursday shift from Dana to Omar",
                Some(EventKind::ShiftChange),
                None,
            ),
            ("Family wants a call before 5", Some(EventKind::Note), None),
            (
                "Dana said she'll call me back at 4",
                Some(EventKind::CallOut),
                Some(Outcome::WillCallBack),
            ),
        ];
        for (text, kind, outcome) in cases {
            let (k, o) = classify(text);
            assert_eq!((k, o), (kind, outcome), "memo: {text}");
        }
    }

    #[test]
    fn before_sets_a_follow_up_time() {
        let d = parse_with_keywords("Family wants a call before 5", &central_now(), &people());
        assert_eq!(
            d.follow_up_at.unwrap().to_rfc3339(),
            "2026-12-16T23:00:00+00:00"
        );
        assert!(d.at.is_none());
    }

    #[test]
    fn call_back_time_is_a_follow_up() {
        let d = parse_with_keywords(
            "Called Dana, she will call back at 4:30",
            &central_now(),
            &people(),
        );
        assert_eq!(d.outcome, Some(Outcome::WillCallBack));
        assert_eq!(
            d.follow_up_at.unwrap().to_rfc3339(),
            "2026-12-16T22:30:00+00:00"
        );
        assert!(d.at.is_none());
    }

    #[test]
    fn am_pm_and_morning_hours() {
        let t = spoken_times("at 9 and at 11:30 am and at 12 pm and at 3", &central_now());
        let hours: Vec<String> = t
            .iter()
            .map(|(_, d)| d.format("%H:%M").to_string())
            .collect();
        assert_eq!(hours, ["15:00", "17:30", "18:00", "21:00"]);
    }

    #[test]
    fn unknown_name_falls_back_to_capitalized_word() {
        let d = parse_with_keywords(
            "Called Priya about Friday, left voicemail",
            &central_now(),
            &[],
        );
        assert_eq!(d.contact_name.as_deref(), Some("Priya"));
    }

    #[test]
    fn names_a_new_client_who_has_no_ticket() {
        let d = parse_with_keywords(
            "Called Dana Pruitt about Mrs. Okafor's Friday shift, she can do it",
            &central_now(),
            &people(),
        );
        assert_eq!(d.contact_name.as_deref(), Some("Dana Pruitt"));
        assert_eq!(d.client_name.as_deref(), Some("Mrs. Okafor"));
        assert!(d.client_is_new);
        assert_eq!(d.client_ref, None);

        let d = parse_with_keywords(
            "Incoming call, need coverage for Henry Vasquez on Saturday",
            &central_now(),
            &[],
        );
        assert_eq!(d.client_name.as_deref(), Some("Henry Vasquez"));
        assert!(d.client_is_new);
    }

    #[test]
    fn a_known_client_is_not_new() {
        let d = parse_with_keywords(
            "Called Omar about Ruth Alder's shift",
            &central_now(),
            &people(),
        );
        assert_eq!(d.client_name.as_deref(), Some("Ruth Alder"));
        assert_eq!(d.client_ref.as_deref(), Some("ref-Ruth Alder"));
        assert!(!d.client_is_new);
    }

    #[test]
    fn days_and_the_caller_are_not_clients() {
        assert_eq!(
            unknown_client("Need someone for Thursday morning", None),
            None
        );
        assert_eq!(unknown_client("Called Dana for Dana", Some("Dana")), None);
        assert_eq!(
            unknown_client("left voicemail, try again later", None),
            None
        );
    }
}
