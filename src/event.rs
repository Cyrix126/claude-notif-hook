use serde_json::Value;

use crate::config::Config;

/// Values of the `UserPromptSubmit` source that a timer produced. A prompt
/// from one of those means the session drives itself, so the user is not
/// waiting on it.
const MACHINE_SOURCES: [&str; 2] = ["loop_wakeup", "schedule_wakeup"];

/// Notification types that only report on something.
const REPORTING: [&str; 3] = [
    "auth_success",
    "elicitation_complete",
    "elicitation_response",
];

#[derive(Debug, Default)]
pub struct HookPayload {
    pub hook_event_name: String,
    pub notification_type: Option<String>,
    pub message: Option<String>,
    pub session_id: Option<String>,
    pub prompt_id: Option<String>,
    pub cwd: Option<String>,
    pub last_assistant_message: Option<String>,
    pub agent_id: Option<String>,
    pub error_type: Option<String>,
    pub source: Option<String>,
    /// Shell commands and agents the session still has in flight. Undocumented
    /// and read field by field, so a payload that renames or retypes one costs
    /// that field alone.
    pub background_tasks: Option<Vec<BackgroundTask>>,
}

#[derive(Debug)]
pub struct BackgroundTask {
    pub status: Option<String>,
}

impl HookPayload {
    pub fn parse(input: &str) -> Option<HookPayload> {
        let root: Value = serde_json::from_str(input).ok()?;
        let text = |key: &str| root.get(key).and_then(Value::as_str).map(str::to_owned);
        Some(HookPayload {
            hook_event_name: text("hook_event_name")?,
            notification_type: text("notification_type"),
            message: text("message"),
            session_id: text("session_id"),
            prompt_id: text("prompt_id"),
            cwd: text("cwd"),
            last_assistant_message: text("last_assistant_message"),
            agent_id: text("agent_id"),
            error_type: text("error_type"),
            source: text("source"),
            background_tasks: root
                .get("background_tasks")
                .and_then(Value::as_array)
                .map(|tasks| {
                    tasks
                        .iter()
                        .map(|task| BackgroundTask {
                            status: task
                                .get("status")
                                .and_then(Value::as_str)
                                .map(str::to_owned),
                        })
                        .collect()
                }),
        })
    }

    /// Whether the session resumes on its own once something finishes.
    fn work_pending(&self) -> bool {
        self.background_tasks
            .as_deref()
            .is_some_and(|tasks| tasks.iter().any(BackgroundTask::is_active))
    }
}

impl BackgroundTask {
    fn is_active(&self) -> bool {
        match self.status.as_deref() {
            Some("completed" | "failed" | "killed" | "stopped" | "cancelled" | "done") => false,
            // An unrecognised or missing status counts as active: a spurious
            // "ready" push is worse than a late one.
            _ => true,
        }
    }
}

pub struct Note {
    pub title: String,
    pub body: String,
    pub priority: u8,
}

pub enum Action {
    /// Claude cannot continue without the user; push every time.
    Blocked {
        note: Note,
        key: String,
    },
    /// The turn ended with work still in flight: stay silent and remember, so
    /// the idle ping that follows ~60s later does not claim the session is
    /// ready.
    Working {
        session: String,
    },
    /// The conversation looks idle; push once per user prompt. `verified_idle`
    /// marks events that carry the task list themselves, which is what lets a
    /// remembered "still working" be cleared.
    Ready {
        note: Note,
        session: String,
        verified_idle: bool,
    },
    /// The user submitted a prompt, so the next idle state is worth a push
    /// again.
    Reset {
        session: String,
    },
    /// A subagent started or finished. Tracked separately from the task list,
    /// which reports background commands.
    AgentStarted {
        session: String,
        agent: String,
    },
    AgentStopped {
        session: String,
        agent: String,
    },
    /// A subagent finished without naming itself; forget every mark for the
    /// session, since each one would otherwise stay for its whole window.
    AgentsFinished {
        session: String,
    },
    Ignore,
}

pub fn classify(p: &HookPayload, cfg: &Config) -> Action {
    let dir = p.cwd.as_deref().map(basename).unwrap_or("?");
    let session = p.session_id.clone().unwrap_or_default();
    let prompt = p.prompt_id.as_deref().unwrap_or("");

    match p.hook_event_name.as_str() {
        "UserPromptSubmit" => match p.source.as_deref() {
            Some(source) if MACHINE_SOURCES.contains(&source) => Action::Ignore,
            _ => Action::Reset { session },
        },

        "SubagentStart" => match p.agent_id.clone() {
            Some(agent) => Action::AgentStarted { session, agent },
            None => Action::Ignore,
        },
        "SubagentStop" => match p.agent_id.clone() {
            Some(agent) => Action::AgentStopped { session, agent },
            None => Action::AgentsFinished { session },
        },

        // The turn ended, on its own terms or on an error. Only an idle
        // session is ready for a new prompt.
        "Stop" | "StopFailure" => {
            if !cfg.ready {
                return Action::Ignore;
            }
            if p.work_pending() {
                return Action::Working { session };
            }
            let failed = p.hook_event_name == "StopFailure";
            let note = if failed {
                Note {
                    title: format!("Claude stopped [{dir}]"),
                    body: p
                        .error_type
                        .clone()
                        .or_else(|| p.message.clone())
                        .unwrap_or_else(|| "the turn ended on an error".into()),
                    priority: 4,
                }
            } else {
                Note {
                    title: format!("Claude ready [{dir}]"),
                    body: p
                        .last_assistant_message
                        .as_deref()
                        .map(|m| truncate(m, cfg.body_max_len))
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| "done".into()),
                    priority: 3,
                }
            };
            Action::Ready {
                note,
                session,
                verified_idle: true,
            }
        }

        "Notification" => {
            let kind = p.notification_type.as_deref().unwrap_or("");
            if REPORTING.contains(&kind) {
                return Action::Ignore;
            }
            let message = p.message.clone().unwrap_or_else(|| kind.to_string());

            // Claude Code's own idle ping, ~60s after the turn ends, and the
            // background-session completion event. Both fire even when the
            // turn ended on running work, and carry no task list, so they
            // defer to what the last Stop recorded.
            if matches!(kind, "idle_prompt" | "agent_completed") {
                if !cfg.ready {
                    return Action::Ignore;
                }
                if p.work_pending() {
                    return Action::Working { session };
                }
                return Action::Ready {
                    note: Note {
                        title: format!("Claude ready [{dir}]"),
                        body: message,
                        priority: 3,
                    },
                    session,
                    verified_idle: p.background_tasks.is_some(),
                };
            }

            // Everything else is Claude asking for something: permission
            // prompts, input requests, MCP dialogs, and any type added later.
            // Better an unexpected push than a missed question.
            if !cfg.blocked {
                return Action::Ignore;
            }
            Action::Blocked {
                key: format!("b:{session}:{prompt}:{kind}:{}", digest(&message)),
                note: Note {
                    title: match kind {
                        "permission_prompt" => format!("Claude needs approval [{dir}]"),
                        _ => format!("Claude needs input [{dir}]"),
                    },
                    body: message,
                    priority: 4,
                },
            }
        }

        _ => Action::Ignore,
    }
}

/// Distinguishes one question from the next within a prompt, so two different
/// requests arriving together both reach the phone.
fn digest(text: &str) -> u64 {
    text.bytes().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x1000_0000_01b3)
    })
}

fn basename(path: &str) -> &str {
    path.rsplit(['/', '\\'])
        .find(|part| !part.is_empty())
        .unwrap_or(path)
}

fn truncate(s: &str, max_chars: usize) -> String {
    let mut out: String = s.chars().take(max_chars).collect();
    if s.chars().count() > max_chars {
        out.push('…');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn payload(event: &str, kind: Option<&str>, tasks: Option<Vec<&str>>) -> HookPayload {
        HookPayload {
            hook_event_name: event.into(),
            notification_type: kind.map(String::from),
            message: Some("May I run rm?".into()),
            session_id: Some("sess1".into()),
            prompt_id: Some("p1".into()),
            cwd: Some("/srv/projects/acme".into()),
            last_assistant_message: Some("All done.".into()),
            agent_id: Some("agent7".into()),
            background_tasks: tasks.map(|v| {
                v.into_iter()
                    .map(|s| BackgroundTask {
                        status: Some(s.into()),
                    })
                    .collect()
            }),
            ..HookPayload::default()
        }
    }

    #[test]
    fn idle_turn_is_ready() {
        let p = payload("Stop", None, Some(vec![]));
        match classify(&p, &Config::default()) {
            Action::Ready {
                note,
                session,
                verified_idle,
            } => {
                assert_eq!(note.title, "Claude ready [acme]");
                assert_eq!(note.body, "All done.");
                assert_eq!(session, "sess1");
                assert!(verified_idle);
            }
            _ => panic!("expected Ready"),
        }
    }

    #[test]
    fn turn_ending_with_work_running_is_silent() {
        let p = payload("Stop", None, Some(vec!["running"]));
        match classify(&p, &Config::default()) {
            Action::Working { session } => assert_eq!(session, "sess1"),
            _ => panic!("expected Working"),
        }
    }

    /// A turn that dies on an error leaves the session waiting for the user.
    #[test]
    fn a_failed_turn_notifies() {
        let mut p = payload("StopFailure", None, Some(vec![]));
        p.error_type = Some("rate_limit".into());
        match classify(&p, &Config::default()) {
            Action::Ready { note, .. } => {
                assert_eq!(note.title, "Claude stopped [acme]");
                assert_eq!(note.body, "rate_limit");
                assert_eq!(note.priority, 4);
            }
            _ => panic!("expected Ready"),
        }
    }

    #[test]
    fn finished_tasks_do_not_hold_back_the_push() {
        let p = payload("Stop", None, Some(vec!["completed", "failed"]));
        assert!(matches!(
            classify(&p, &Config::default()),
            Action::Ready { .. }
        ));
    }

    #[test]
    fn unknown_status_counts_as_running() {
        let p = payload("Stop", None, Some(vec!["something-new"]));
        assert!(matches!(
            classify(&p, &Config::default()),
            Action::Working { .. }
        ));
    }

    /// A build that reports no task list must still notify.
    #[test]
    fn absent_task_list_still_notifies() {
        let p = payload("Stop", None, None);
        assert!(matches!(
            classify(&p, &Config::default()),
            Action::Ready { .. }
        ));
    }

    #[test]
    fn permission_prompt_is_blocked_class() {
        let p = payload("Notification", Some("permission_prompt"), None);
        match classify(&p, &Config::default()) {
            Action::Blocked { note, key } => {
                assert_eq!(note.priority, 4);
                assert_eq!(note.title, "Claude needs approval [acme]");
                assert!(key.starts_with("b:sess1:p1:permission_prompt:"));
            }
            _ => panic!("expected Blocked"),
        }
    }

    /// Two different questions inside one prompt must not share a key, or the
    /// second is dropped as a repeat of the first.
    #[test]
    fn two_questions_get_two_keys() {
        let mut first = payload("Notification", Some("permission_prompt"), None);
        first.message = Some("May I run rm -rf /tmp/a?".into());
        let mut second = payload("Notification", Some("permission_prompt"), None);
        second.message = Some("May I push to origin/main?".into());

        let key = |p| match classify(p, &Config::default()) {
            Action::Blocked { key, .. } => key,
            _ => panic!("expected Blocked"),
        };
        assert_ne!(key(&first), key(&second));
    }

    #[test]
    fn idle_ping_cannot_clear_a_remembered_working_state() {
        let p = payload("Notification", Some("idle_prompt"), None);
        match classify(&p, &Config::default()) {
            Action::Ready { verified_idle, .. } => assert!(!verified_idle),
            _ => panic!("expected Ready"),
        }
    }

    #[test]
    fn idle_ping_carrying_running_work_is_silent() {
        let p = payload("Notification", Some("idle_prompt"), Some(vec!["running"]));
        assert!(matches!(
            classify(&p, &Config::default()),
            Action::Working { .. }
        ));
    }

    #[test]
    fn subagent_lifecycle_is_tracked() {
        match classify(&payload("SubagentStart", None, None), &Config::default()) {
            Action::AgentStarted { session, agent } => {
                assert_eq!((session.as_str(), agent.as_str()), ("sess1", "agent7"));
            }
            _ => panic!("expected AgentStarted"),
        }
        match classify(&payload("SubagentStop", None, None), &Config::default()) {
            Action::AgentStopped { session, agent } => {
                assert_eq!((session.as_str(), agent.as_str()), ("sess1", "agent7"));
            }
            _ => panic!("expected AgentStopped"),
        }
    }

    /// Without an agent id there is nothing to match the start against, so
    /// the session's marks all go.
    #[test]
    fn an_unnamed_subagent_stop_forgets_them_all() {
        let mut p = payload("SubagentStop", None, None);
        p.agent_id = None;
        match classify(&p, &Config::default()) {
            Action::AgentsFinished { session } => assert_eq!(session, "sess1"),
            _ => panic!("expected AgentsFinished"),
        }
    }

    #[test]
    fn prompt_submission_resets() {
        match classify(&payload("UserPromptSubmit", None, None), &Config::default()) {
            Action::Reset { session } => assert_eq!(session, "sess1"),
            _ => panic!("expected Reset"),
        }
    }

    /// A session woken by its own timer is not one the user waits on.
    #[test]
    fn a_timer_prompt_does_not_rearm_the_push() {
        for source in MACHINE_SOURCES {
            let mut p = payload("UserPromptSubmit", None, None);
            p.source = Some(source.into());
            assert!(
                matches!(classify(&p, &Config::default()), Action::Ignore),
                "{source}"
            );
        }
    }

    #[test]
    fn reporting_types_are_ignored() {
        for kind in REPORTING {
            let p = payload("Notification", Some(kind), None);
            assert!(
                matches!(classify(&p, &Config::default()), Action::Ignore),
                "{kind}"
            );
        }
        let p = payload("PreToolUse", None, None);
        assert!(matches!(classify(&p, &Config::default()), Action::Ignore));
    }

    /// Anything asking something of the user must get through, including
    /// notification types this build has never heard of.
    #[test]
    fn every_request_for_the_user_notifies() {
        for kind in [
            "permission_prompt",
            "agent_needs_input",
            "elicitation_dialog",
            "elicitation_url_dialog",
            "a_type_added_next_year",
            "",
        ] {
            let p = payload("Notification", Some(kind), None);
            match classify(&p, &Config::default()) {
                Action::Blocked { note, .. } => assert_eq!(note.priority, 4, "{kind}"),
                _ => panic!("expected Blocked for {kind:?}"),
            }
        }
    }

    #[test]
    fn classes_can_be_disabled() {
        let cfg: Config = toml::from_str("ready = false").unwrap();
        assert!(matches!(
            classify(&payload("Stop", None, Some(vec![])), &cfg),
            Action::Ignore
        ));
        assert!(matches!(
            classify(
                &payload("Notification", Some("permission_prompt"), None),
                &cfg
            ),
            Action::Blocked { .. }
        ));

        let cfg: Config = toml::from_str("blocked = false").unwrap();
        assert!(matches!(
            classify(
                &payload("Notification", Some("permission_prompt"), None),
                &cfg
            ),
            Action::Ignore
        ));
        assert!(matches!(
            classify(&payload("Stop", None, Some(vec![])), &cfg),
            Action::Ready { .. }
        ));
    }

    /// Turning the ready class off must silence the idle events. Handing
    /// them to the request class would push them at high priority.
    #[test]
    fn disabling_ready_silences_the_idle_events() {
        let cfg: Config = toml::from_str("ready = false").unwrap();
        for kind in ["idle_prompt", "agent_completed"] {
            let p = payload("Notification", Some(kind), None);
            assert!(
                matches!(classify(&p, &cfg), Action::Ignore),
                "{kind} reached the request class"
            );
        }
    }

    /// One field of an unexpected type costs that field, leaving the rest of
    /// the payload usable.
    #[test]
    fn a_mistyped_field_does_not_lose_the_payload() {
        let p = HookPayload::parse(
            r#"{"hook_event_name":"Stop","session_id":12345,"cwd":"/srv/acme",
                "last_assistant_message":"done","background_tasks":{"id":"x"}}"#,
        )
        .expect("the payload still parses");
        assert_eq!(p.hook_event_name, "Stop");
        assert_eq!(p.cwd.as_deref(), Some("/srv/acme"));
        assert!(
            p.session_id.is_none(),
            "the mistyped field is the only loss"
        );
        assert!(p.background_tasks.is_none());
        assert!(matches!(
            classify(&p, &Config::default()),
            Action::Ready { .. }
        ));
    }

    #[test]
    fn payloads_without_an_event_name_are_refused() {
        assert!(HookPayload::parse("{}").is_none());
        assert!(HookPayload::parse("not json").is_none());
    }

    #[test]
    fn basename_survives_odd_paths() {
        assert_eq!(basename("/srv/projects/acme"), "acme");
        assert_eq!(basename("/srv/projects/acme/"), "acme");
        assert_eq!(basename("/"), "/");
        assert_eq!(basename(""), "");
        assert_eq!(basename(r"C:\work\acme"), "acme");
    }

    #[test]
    fn truncate_is_char_safe() {
        assert_eq!(truncate("héllo wörld", 5), "héllo…");
        assert_eq!(truncate("short", 180), "short");
    }
}
