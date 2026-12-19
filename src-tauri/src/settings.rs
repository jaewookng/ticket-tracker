//! App settings, stored as one JSON value in tickets.db.

use serde::{Deserialize, Serialize};
use url::Url;

/// The greeting a new install starts with. Change it in Settings, by typing
/// or by saying it.
pub const DEFAULT_GREETING: &str = "Thank you for calling, how can I help you?";

/// Greetings earlier versions used as their default. A computer still on one
/// of these never chose it, so it moves to today's default; any greeting
/// someone typed or said themselves is kept.
const OLD_DEFAULT_GREETINGS: &[&str] =
    &["Thank you for calling Home Instead, this is Jay speaking"];

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    // Follow-up rules.
    /// Minutes to wait after a voicemail or text before following up.
    pub followup_min: i64,
    /// Shorter wait used when the shift starts soon.
    pub urgent_followup_min: i64,
    /// A shift that starts within this many hours counts as soon.
    pub urgent_window_hours: i64,
    /// Default wait when someone says they will call back.
    pub callback_min: i64,

    // Privacy.
    /// Transcripts of memos and calls are cleared after this many days.
    pub transcript_retention_days: i64,

    // Speech to text (whisper.cpp command line).
    pub whisper_cli_path: String,
    pub whisper_model_path: String,

    // Local language model (Ollama). Only localhost addresses are allowed.
    pub ollama_enabled: bool,
    pub ollama_url: String,
    pub ollama_model: String,

    // Hotkeys.
    pub ptt_shortcut: String,
    pub type_shortcut: String,

    // Recording calls from the greeting.
    /// Must be ticked before greeting recording can be turned on.
    pub agency_approved_recording: bool,
    pub greeting_recording_enabled: bool,
    pub greeting_phrase: String,
    /// Command for a local wake-phrase listener. It prints a line containing
    /// WAKE when it hears the greeting.
    pub wake_command: String,
    /// Stop a call recording after this many seconds of silence.
    pub silence_stop_secs: u64,
    /// Microphone name. Empty means the Windows default.
    pub mic_device: String,

    // Link to the WellSky database made by the ingestion tool (read only).
    pub wellsky_db_path: String,
    /// A SELECT that returns columns named ref and name, and optionally phone
    /// and role (caregiver or client).
    pub wellsky_people_query: String,

    pub notifications_enabled: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            followup_min: 30,
            urgent_followup_min: 15,
            urgent_window_hours: 4,
            callback_min: 30,
            transcript_retention_days: 30,
            whisper_cli_path: String::new(),
            whisper_model_path: String::new(),
            ollama_enabled: false,
            ollama_url: "http://127.0.0.1:11434".into(),
            ollama_model: "qwen3:4b".into(),
            ptt_shortcut: "Ctrl+Alt+Space".into(),
            type_shortcut: "Ctrl+Alt+Shift+Space".into(),
            agency_approved_recording: false,
            greeting_recording_enabled: false,
            greeting_phrase: DEFAULT_GREETING.into(),
            wake_command: String::new(),
            silence_stop_secs: 45,
            mic_device: String::new(),
            wellsky_db_path: String::new(),
            wellsky_people_query: String::new(),
            notifications_enabled: true,
        }
    }
}

impl Settings {
    /// Reads settings saved by this or any earlier or later version.
    ///
    /// Every saved value is kept. A key that is missing gets today's default,
    /// and a value that no longer fits its field falls back to the default
    /// for that one field only, so one bad value never resets the rest.
    /// A changed default (say a new Ollama model) never replaces a saved value.
    pub fn from_saved(raw: &str) -> Settings {
        let Ok(serde_json::Value::Object(saved)) = serde_json::from_str(raw) else {
            log::warn!("Saved settings aren't readable; using defaults without overwriting them.");
            return Settings::default();
        };
        let mut merged = match serde_json::to_value(Settings::default()) {
            Ok(serde_json::Value::Object(map)) => map,
            _ => return Settings::default(),
        };
        for (key, value) in saved {
            if !merged.contains_key(&key) {
                continue; // From another version; kept in the database by save_settings.
            }
            let mut trial = merged.clone();
            trial.insert(key.clone(), value.clone());
            if serde_json::from_value::<Settings>(serde_json::Value::Object(trial)).is_ok() {
                merged.insert(key, value);
            } else {
                log::warn!("Saved setting '{key}' doesn't fit this version; using its default.");
            }
        }
        let mut settings: Settings =
            serde_json::from_value(serde_json::Value::Object(merged)).unwrap_or_default();
        if OLD_DEFAULT_GREETINGS.contains(&settings.greeting_phrase.trim()) {
            settings.greeting_phrase = DEFAULT_GREETING.into();
        }
        settings
    }

    /// The JSON to store: these settings laid over what was saved before, so
    /// keys that only another version knows about are kept.
    pub fn to_saved(&self, previous: Option<&str>) -> serde_json::Result<String> {
        let mut out = match previous.and_then(|p| serde_json::from_str(p).ok()) {
            Some(serde_json::Value::Object(map)) => map,
            _ => serde_json::Map::new(),
        };
        if let serde_json::Value::Object(now) = serde_json::to_value(self)? {
            out.extend(now);
        }
        serde_json::to_string(&serde_json::Value::Object(out))
    }

    /// Checks the settings before they are saved. Returns a message the user
    /// can act on.
    pub fn validate(&self) -> Result<(), String> {
        let minutes = [
            ("Follow-up wait", self.followup_min),
            ("Urgent follow-up wait", self.urgent_followup_min),
            ("Call-back wait", self.callback_min),
        ];
        for (label, value) in minutes {
            if !(1..=24 * 60).contains(&value) {
                return Err(format!("{label} must be between 1 and 1440 minutes."));
            }
        }
        if !(0..=72).contains(&self.urgent_window_hours) {
            return Err("The urgent window must be between 0 and 72 hours.".into());
        }
        if !(1..=365).contains(&self.transcript_retention_days) {
            return Err("Transcripts must be kept between 1 and 365 days.".into());
        }
        if !(5..=600).contains(&self.silence_stop_secs) {
            return Err("Silence before stopping must be between 5 and 600 seconds.".into());
        }
        if self.greeting_recording_enabled && !self.agency_approved_recording {
            return Err(
                "Greeting recording stays off until you confirm the agency allows recording calls."
                    .into(),
            );
        }
        ensure_localhost(&self.ollama_url)?;
        if self.ptt_shortcut.trim().is_empty() || self.type_shortcut.trim().is_empty() {
            return Err("Both hotkeys need a value.".into());
        }
        if self
            .ptt_shortcut
            .trim()
            .eq_ignore_ascii_case(self.type_shortcut.trim())
        {
            return Err("The two hotkeys must be different.".into());
        }
        Ok(())
    }

    pub fn whisper_ready(&self) -> bool {
        !self.whisper_cli_path.trim().is_empty() && !self.whisper_model_path.trim().is_empty()
    }
}

/// Client data must never leave the laptop, so Ollama is only reached on
/// this machine.
pub fn ensure_localhost(raw: &str) -> Result<Url, String> {
    let url = Url::parse(raw.trim()).map_err(|_| format!("'{raw}' isn't a valid address."))?;
    if url.scheme() != "http" && url.scheme() != "https" {
        return Err("The Ollama address must start with http://".into());
    }
    let local = match url.host() {
        Some(url::Host::Domain(d)) => d.eq_ignore_ascii_case("localhost"),
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    };
    if !local {
        return Err("Ollama must run on this laptop (localhost or 127.0.0.1).".into());
    }
    Ok(url)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_valid_and_private() {
        let s = Settings::default();
        assert!(s.validate().is_ok());
        assert!(!s.greeting_recording_enabled);
        assert!(!s.ollama_enabled);
    }

    #[test]
    fn ollama_must_be_local() {
        assert!(ensure_localhost("http://127.0.0.1:11434").is_ok());
        assert!(ensure_localhost("http://localhost:11434").is_ok());
        assert!(ensure_localhost("http://[::1]:11434").is_ok());
        assert!(ensure_localhost("http://192.168.1.20:11434").is_err());
        assert!(ensure_localhost("https://api.example.com").is_err());
        assert!(ensure_localhost("file:///etc/passwd").is_err());
        assert!(ensure_localhost("http://localhost.example.com").is_err());
    }

    #[test]
    fn recording_needs_agency_ok() {
        let s = Settings {
            greeting_recording_enabled: true,
            ..Settings::default()
        };
        assert!(s.validate().is_err());
        let s = Settings {
            greeting_recording_enabled: true,
            agency_approved_recording: true,
            ..Settings::default()
        };
        assert!(s.validate().is_ok());
    }

    /// What a computer set up on 0.1.1 saved, before the default model changed.
    const SAVED_ON_0_1_1: &str = r#"{
        "followup_min": 20, "ollama_enabled": true, "ollama_model": "llama3.2:3b",
        "ollama_url": "http://localhost:11500", "whisper_cli_path": "C:\\whisper\\whisper-cli.exe",
        "whisper_model_path": "C:\\whisper\\ggml-base.en.bin", "mic_device": "Headset",
        "ptt_shortcut": "Ctrl+Alt+M", "notifications_enabled": false
    }"#;

    #[test]
    fn saved_settings_win_over_changed_defaults() {
        let s = Settings::from_saved(SAVED_ON_0_1_1);
        assert_eq!(Settings::default().ollama_model, "qwen3:4b");
        assert_eq!(s.ollama_model, "llama3.2:3b");
        assert!(s.ollama_enabled);
        assert_eq!(s.ollama_url, "http://localhost:11500");
        assert_eq!(s.whisper_cli_path, r"C:\whisper\whisper-cli.exe");
        assert_eq!(s.whisper_model_path, r"C:\whisper\ggml-base.en.bin");
        assert_eq!(s.mic_device, "Headset");
        assert_eq!(s.ptt_shortcut, "Ctrl+Alt+M");
        assert!(!s.notifications_enabled);
        assert_eq!(s.followup_min, 20);
        // Keys it never saved get today's defaults.
        assert_eq!(s.transcript_retention_days, 30);
    }

    #[test]
    fn the_old_default_greeting_moves_to_the_new_one() {
        let old = Settings::from_saved(
            r#"{"greeting_phrase": "Thank you for calling Home Instead, this is Jay speaking"}"#,
        );
        assert_eq!(old.greeting_phrase, DEFAULT_GREETING);
        assert!(!DEFAULT_GREETING.contains("Home Instead"));
        let own = Settings::from_saved(r#"{"greeting_phrase": "Good morning, scheduling"}"#);
        assert_eq!(own.greeting_phrase, "Good morning, scheduling");
    }

    #[test]
    fn one_bad_value_keeps_the_others() {
        let s = Settings::from_saved(
            r#"{"followup_min": "twenty", "ollama_enabled": true, "ollama_model": "llama3.2:3b"}"#,
        );
        assert_eq!(s.followup_min, Settings::default().followup_min);
        assert!(s.ollama_enabled);
        assert_eq!(s.ollama_model, "llama3.2:3b");
    }

    #[test]
    fn unreadable_settings_fall_back_to_defaults() {
        assert_eq!(Settings::from_saved("not json"), Settings::default());
        assert_eq!(Settings::from_saved("[1, 2]"), Settings::default());
    }

    #[test]
    fn saving_keeps_keys_from_other_versions() {
        let s = Settings::from_saved(r#"{"ollama_enabled": true, "added_in_0_2": "keep me"}"#);
        let raw = s
            .to_saved(Some(
                r#"{"ollama_enabled": true, "added_in_0_2": "keep me"}"#,
            ))
            .unwrap();
        let v: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(v["added_in_0_2"], "keep me");
        assert_eq!(v["ollama_enabled"], true);
        assert_eq!(Settings::from_saved(&raw), s);
    }

    #[test]
    fn old_settings_json_gets_new_defaults() {
        let s: Settings = serde_json::from_str(r#"{"followup_min": 20}"#).unwrap();
        assert_eq!(s.followup_min, 20);
        assert_eq!(s.transcript_retention_days, 30);
    }
}
