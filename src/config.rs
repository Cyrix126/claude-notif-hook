use serde::{Deserialize, Serialize};

/// Directory and file name under `$XDG_CONFIG_HOME`, resolved by confy to
/// `~/.config/claude-notif/config.toml`.
const APP: &str = "claude-notif";
const FILE: &str = "config";

#[derive(Debug, Serialize, Deserialize)]
pub struct Config {
    #[serde(default = "d_url")]
    pub url: String,
    #[serde(default = "d_topic")]
    pub topic: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
    #[serde(default = "d_timeout")]
    pub timeout_secs: u64,
    /// Push when the conversation goes idle with nothing left running.
    #[serde(default = "d_true", alias = "stop")]
    pub ready: bool,
    /// Push when Claude cannot continue without the user: permission
    /// prompts and input requests.
    #[serde(default = "d_true", alias = "notification")]
    pub blocked: bool,
    /// Characters of Claude's closing message carried in a ready push.
    #[serde(default = "d_max", alias = "stop_max_len")]
    pub body_max_len: usize,
    /// Backstop for the one-ready-push-per-prompt guard, in case no prompt
    /// submission arrives to clear it.
    #[serde(default = "d_ready_window")]
    pub ready_window_secs: u64,
    /// How long a remembered "work still running" keeps the idle ping quiet.
    /// Covers the longest job worth waiting on.
    #[serde(default = "d_working_window")]
    pub working_window_secs: u64,
    /// How long a started subagent counts as running if its finish is never
    /// seen. Keeps a lost event from muting the session for good.
    #[serde(default = "d_agent_window")]
    pub agent_window_secs: u64,
    /// How long one push covers the same question.
    #[serde(default = "d_blocked_window")]
    pub blocked_window_secs: u64,
    /// Attach a tap-to-open link to the session (needs Remote Control active).
    #[serde(default = "d_true")]
    pub link: bool,
    /// Base of that link; the session id is appended. The app's own scheme
    /// opens it directly; `https://claude.ai/code` depends on Android having
    /// verified the domain.
    #[serde(default = "d_link_base")]
    pub link_base: String,
}

fn d_url() -> String {
    "http://127.0.0.1:2586".into()
}
fn d_topic() -> String {
    "claude".into()
}
fn d_timeout() -> u64 {
    3
}
fn d_true() -> bool {
    true
}
fn d_max() -> usize {
    180
}
fn d_ready_window() -> u64 {
    1800
}
fn d_working_window() -> u64 {
    7200
}
fn d_agent_window() -> u64 {
    1800
}
fn d_blocked_window() -> u64 {
    10
}
fn d_link_base() -> String {
    "claude://code".into()
}

impl Default for Config {
    fn default() -> Self {
        Self {
            url: d_url(),
            topic: d_topic(),
            token: None,
            timeout_secs: d_timeout(),
            ready: d_true(),
            blocked: d_true(),
            body_max_len: d_max(),
            ready_window_secs: d_ready_window(),
            working_window_secs: d_working_window(),
            agent_window_secs: d_agent_window(),
            blocked_window_secs: d_blocked_window(),
            link: d_true(),
            link_base: d_link_base(),
        }
    }
}

impl Config {
    /// Reads the config file. Writing it belongs to `install`, so a missing
    /// file leaves the defaults in place.
    pub fn load() -> Config {
        let Ok(path) = confy::get_configuration_file_path(APP, FILE) else {
            return Config::default();
        };
        if !path.exists() {
            return Config::default();
        }
        match confy::load::<Config>(APP, FILE) {
            Ok(cfg) => cfg.usable(),
            Err(err) => {
                eprintln!("claude-notif-hook: {}: {err}", path.display());
                Config::default()
            }
        }
    }

    /// Replaces values that would stop every push with their defaults.
    fn usable(mut self) -> Config {
        if self.url.trim().is_empty() {
            self.url = d_url();
        }
        if self.topic.trim().is_empty() {
            self.topic = d_topic();
        }
        if self.timeout_secs == 0 {
            self.timeout_secs = d_timeout();
        }
        if self.body_max_len == 0 {
            self.body_max_len = d_max();
        }
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The defaults the struct hands out and the ones serde applies to an
    /// empty file are the same.
    #[test]
    fn defaults_agree_with_serde() {
        let empty: Config = toml_from_empty();
        let default = Config::default();
        assert_eq!(empty.url, default.url);
        assert_eq!(empty.topic, default.topic);
        assert_eq!(empty.timeout_secs, default.timeout_secs);
        assert_eq!(empty.body_max_len, default.body_max_len);
        assert_eq!(empty.ready_window_secs, default.ready_window_secs);
        assert_eq!(empty.working_window_secs, default.working_window_secs);
        assert_eq!(empty.agent_window_secs, default.agent_window_secs);
        assert_eq!(empty.link_base, default.link_base);
        assert!(empty.ready && empty.blocked && empty.link);
        assert!(default.token.is_none());
    }

    /// The shipped sample parses, and its keys reach the struct.
    #[test]
    fn shipped_sample_parses() {
        let text = include_str!("../default-config.toml");
        let cfg: Config = basic_toml_parse(text);
        assert_eq!(cfg.topic, "claude");
        assert_eq!(cfg.link_base, "claude://code");
        assert_eq!(cfg.token.as_deref(), Some("tk_CHANGEME"));
    }

    /// The names used before the ready/blocked rename still load.
    #[test]
    fn legacy_keys_still_load() {
        let cfg: Config = basic_toml_parse("stop = false\nnotification = false\nstop_max_len = 40");
        assert!(!cfg.ready && !cfg.blocked);
        assert_eq!(cfg.body_max_len, 40);
    }

    /// Values that would silence every push give way to the defaults.
    #[test]
    fn unusable_values_fall_back() {
        let cfg: Config =
            basic_toml_parse("url = \"\"\ntopic = \"  \"\ntimeout_secs = 0\nbody_max_len = 0")
                .usable();
        assert_eq!(cfg.url, d_url());
        assert_eq!(cfg.topic, d_topic());
        assert_eq!(cfg.timeout_secs, d_timeout());
        assert_eq!(cfg.body_max_len, d_max());
    }

    fn toml_from_empty() -> Config {
        basic_toml_parse("")
    }

    fn basic_toml_parse(text: &str) -> Config {
        toml::from_str(text).expect("config parses")
    }
}
