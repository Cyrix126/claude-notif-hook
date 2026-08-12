mod config;
mod dedupe;
mod event;
mod install;

use std::{io::Read, path::PathBuf, process::ExitCode};

use clap::{Parser, Subcommand};

use event::Action;

#[derive(Parser)]
#[command(
    version,
    about = "Push a phone notification when Claude Code is waiting for you",
    after_help = "Reads a Claude Code hook payload on stdin and publishes to an ntfy server.\n\
                  Run `claude-notif-hook install` first; see the README.\n\n\
                  Configuration: ${XDG_CONFIG_HOME:-~/.config}/claude-notif/config.toml"
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
    /// Publish here, overriding the configured topic
    #[arg(long)]
    topic: Option<String>,
}

#[derive(Subcommand)]
enum Command {
    /// Write the config and register the hooks in Claude Code's settings
    Install {
        /// Settings file to update [default: ~/.claude/settings.json]
        #[arg(long)]
        settings: Option<PathBuf>,
    },
}

fn main() -> ExitCode {
    // Arguments come before stdin: --help from a terminal must not block on
    // it. try_parse keeps clap from exiting non-zero, which a Stop hook would
    // read as a request to block.
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(err) => {
            let _ = err.print();
            return ExitCode::SUCCESS;
        }
    };

    match cli.command {
        Some(Command::Install { settings }) => match install::run(settings) {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("install failed: {err}");
                ExitCode::FAILURE
            }
        },
        // Every hook failure exits 0, so a broken notifier never breaks the
        // session.
        None => {
            let _ = notify(cli.topic);
            ExitCode::SUCCESS
        }
    }
}

fn notify(topic: Option<String>) -> Option<()> {
    let mut cfg = config::Config::load();
    if let Some(topic) = topic {
        cfg.topic = topic;
    }

    let mut input = String::new();
    std::io::stdin().read_to_string(&mut input).ok()?;
    let payload = event::HookPayload::parse(&input)?;

    match event::classify(&payload, &cfg) {
        Action::Ignore => None,
        Action::Reset { session } => {
            dedupe::clear(&ready_key(&session));
            dedupe::clear(&working_key(&session));
            // A prompt means the user is at the keyboard: any subagent mark
            // left behind by an interrupted turn goes with it.
            dedupe::clear_prefix(&agent_prefix(&session));
            None
        }
        Action::Working { session } => {
            dedupe::mark(&working_key(&session));
            None
        }
        Action::AgentStarted { session, agent } => {
            dedupe::mark(&agent_key(&session, &agent));
            None
        }
        Action::AgentStopped { session, agent } => {
            dedupe::clear(&agent_key(&session, &agent));
            None
        }
        Action::AgentsFinished { session } => {
            dedupe::clear_prefix(&agent_prefix(&session));
            None
        }
        Action::Blocked { note, key } => {
            if dedupe::is_marked(&key, cfg.blocked_window_secs) {
                return None;
            }
            send(&cfg, &note, session_link(&cfg).as_deref())?;
            // Marked once it is on the phone, so a failed send leaves the
            // repeat free to carry the question.
            dedupe::mark(&key);
            Some(())
        }
        Action::Ready {
            note,
            session,
            verified_idle,
        } => {
            // A subagent still running keeps the session busy whether or not it
            // shows up in the task list.
            if dedupe::any_marked_with_prefix(&agent_prefix(&session), cfg.agent_window_secs) {
                return None;
            }
            if verified_idle {
                dedupe::clear(&working_key(&session));
            } else if dedupe::is_marked(&working_key(&session), cfg.working_window_secs) {
                // The last turn ended on running work and nothing has reported
                // otherwise since.
                return None;
            }
            // Claude Code signals readiness more than once (the turn ending,
            // then its own idle ping); the user gets one push per prompt.
            if dedupe::is_marked(&ready_key(&session), cfg.ready_window_secs) {
                return None;
            }
            send(&cfg, &note, session_link(&cfg).as_deref())?;
            dedupe::mark(&ready_key(&session));
            Some(())
        }
    }
}

fn ready_key(session: &str) -> String {
    format!("r:{session}")
}

fn working_key(session: &str) -> String {
    format!("w:{session}")
}

fn agent_prefix(session: &str) -> String {
    format!("a:{session}:")
}

fn agent_key(session: &str, agent: &str) -> String {
    format!("{}{agent}", agent_prefix(session))
}

/// Link that opens this conversation. The cloud session id is exposed as
/// `CLAUDE_CODE_BRIDGE_SESSION_ID` only while Remote Control is active; without
/// it there is no shareable session URL, so the notification carries no link.
fn session_link(cfg: &config::Config) -> Option<String> {
    if !cfg.link {
        return None;
    }
    let id = std::env::var("CLAUDE_CODE_BRIDGE_SESSION_ID").ok()?;
    Some(format!("{}/{}", cfg.link_base.trim_end_matches('/'), id))
}

fn send(cfg: &config::Config, note: &event::Note, click: Option<&str>) -> Option<()> {
    let agent = ureq::AgentBuilder::new()
        .timeout(std::time::Duration::from_secs(cfg.timeout_secs))
        .build();
    let url = format!("{}/{}", cfg.url.trim_end_matches('/'), cfg.topic);
    // Title goes in the query string: header values are ASCII-only while
    // titles may carry UTF-8 directory names.
    let mut req = agent
        .post(&url)
        .query("title", &note.title)
        .query("priority", &note.priority.to_string());
    if let Some(click) = click {
        req = req.query("click", click);
    }
    if let Some(token) = &cfg.token {
        req = req.set("Authorization", &format!("Bearer {token}"));
    }
    match req.send_string(&note.body) {
        Ok(_) => Some(()),
        // stderr reaches the hook log, which is the only place a silent
        // notifier can be diagnosed from.
        Err(err) => {
            eprintln!("claude-notif-hook: publishing to {url}: {err}");
            None
        }
    }
}
