use std::{
    io,
    path::{Path, PathBuf},
};

use serde_json::{Map, Value, json};

/// Events the hook must be registered on. Notification, Stop and StopFailure
/// produce the pushes; the rest keep track of what the session is doing.
const EVENTS: [&str; 6] = [
    "Notification",
    "Stop",
    "StopFailure",
    "UserPromptSubmit",
    "SubagentStart",
    "SubagentStop",
];

const CONFIG_TEMPLATE: &str = include_str!("../default-config.toml");

pub fn run(settings: Option<PathBuf>) -> io::Result<()> {
    let binary = std::env::current_exe()?;
    let settings = match settings {
        Some(path) => path,
        None => default_settings_path()?,
    };

    write_config()?;
    register(&settings, &binary)?;

    say("\nSet url and token in the config, then check the phone steps in the README.");
    Ok(())
}

/// Writes the shipped sample to the config path, leaving an existing file be
/// apart from its permissions: the token inside is worth keeping private
/// whoever created it.
fn write_config() -> io::Result<()> {
    let path = config_path()?;
    if path.exists() {
        restrict(&path)?;
        say(&format!("config already at {}", path.display()));
        return Ok(());
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(&path, CONFIG_TEMPLATE)?;
    restrict(&path)?;
    say(&format!("config written to {}", path.display()));
    Ok(())
}

/// A closed pipe ends the message and lets the process carry on; `println!`
/// panics there.
fn say(message: &str) {
    use io::Write;
    let _ = writeln!(io::stdout(), "{message}");
}

/// The token lives here, so keep the file to its owner.
#[cfg(unix)]
fn restrict(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
}

#[cfg(not(unix))]
fn restrict(_path: &Path) -> io::Result<()> {
    Ok(())
}

/// Adds the hook to every event it needs, keeping the rest of the settings
/// file as it was.
fn register(settings: &Path, binary: &Path) -> io::Result<()> {
    let original = match std::fs::read_to_string(settings) {
        Ok(text) => text,
        Err(err) if err.kind() == io::ErrorKind::NotFound => "{}".into(),
        // Rewriting a file that could not be read would drop everything in it.
        Err(err) => {
            return Err(io::Error::new(
                err.kind(),
                format!("{}: {err}", settings.display()),
            ));
        }
    };
    let mut root: Value = serde_json::from_str(&original).map_err(|e| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{}: {e}", settings.display()),
        )
    })?;
    if !root.is_object() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{} does not hold a JSON object", settings.display()),
        ));
    }

    let command = binary.display().to_string();
    let hooks = root
        .as_object_mut()
        .expect("checked above")
        .entry("hooks")
        .or_insert_with(|| Value::Object(Map::new()));
    if !hooks.is_object() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "the hooks entry does not hold a JSON object",
        ));
    }
    let hooks = hooks.as_object_mut().expect("checked above");

    let mut added = Vec::new();
    for event in EVENTS {
        let entries = hooks
            .entry(event)
            .or_insert_with(|| Value::Array(Vec::new()));
        let Some(entries) = entries.as_array_mut() else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("the {event} entry does not hold a JSON array"),
            ));
        };
        if entries.iter().any(|e| mentions(e, &command)) {
            continue;
        }
        entries.push(json!({
            "hooks": [ {
                "type": "command",
                "command": command,
                // An args list makes Claude Code spawn the binary directly, so
                // a path holding a space or a shell character still runs.
                "args": [],
                "async": true,
                "timeout": 10,
            } ]
        }));
        added.push(event);
    }

    if added.is_empty() {
        say(&format!(
            "hooks already registered in {}",
            settings.display()
        ));
        return Ok(());
    }

    if settings.exists() {
        let backup = with_suffix(settings, ".bak");
        std::fs::copy(settings, &backup)?;
        say(&format!(
            "backed up {} to {}",
            settings.display(),
            backup.display()
        ));
    } else if let Some(dir) = settings.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut text = serde_json::to_string_pretty(&root)?;
    text.push('\n');
    std::fs::write(settings, text)?;
    say(&format!(
        "registered {} on {}",
        added.join(", "),
        settings.display()
    ));
    Ok(())
}

/// Whether a settings entry already runs this binary, wherever it was
/// installed from.
fn mentions(entry: &Value, command: &str) -> bool {
    let name = file_name(command);
    entry
        .get("hooks")
        .and_then(Value::as_array)
        .is_some_and(|hooks| {
            hooks
                .iter()
                .filter_map(|h| h.get("command").and_then(Value::as_str))
                .any(|c| file_name(c) == name)
        })
}

fn file_name(command: &str) -> &str {
    command
        .rsplit(['/', '\\'])
        .find(|part| !part.is_empty())
        .unwrap_or(command)
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

fn config_path() -> io::Result<PathBuf> {
    Ok(base_dir("XDG_CONFIG_HOME", ".config")?.join("claude-notif/config.toml"))
}

fn default_settings_path() -> io::Result<PathBuf> {
    Ok(home()?.join(".claude/settings.json"))
}

fn base_dir(var: &str, fallback: &str) -> io::Result<PathBuf> {
    match std::env::var(var) {
        Ok(dir) if !dir.is_empty() => Ok(PathBuf::from(dir)),
        _ => Ok(home()?.join(fallback)),
    }
}

fn home() -> io::Result<PathBuf> {
    std::env::var("HOME")
        .map(PathBuf::from)
        .map_err(|_| io::Error::new(io::ErrorKind::NotFound, "HOME is unset"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("cnh-install-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("settings.json")
    }

    fn read(path: &Path) -> Value {
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
    }

    #[test]
    fn registers_every_event() {
        let path = temp("fresh");
        let _ = std::fs::remove_file(&path);
        register(&path, Path::new("/opt/cnh")).unwrap();

        let root = read(&path);
        let hooks = root["hooks"].as_object().unwrap();
        assert_eq!(hooks.len(), EVENTS.len());
        for event in EVENTS {
            let entry = &hooks[event][0]["hooks"][0];
            assert_eq!(entry["command"], "/opt/cnh");
            assert_eq!(
                entry["args"],
                serde_json::json!([]),
                "exec form, so a path with a space runs"
            );
            assert_eq!(entry["async"], true);
            assert_eq!(entry["timeout"], 10);
        }
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn running_twice_changes_nothing() {
        let path = temp("idempotent");
        let _ = std::fs::remove_file(&path);
        register(&path, Path::new("/opt/cnh")).unwrap();
        let once = std::fs::read_to_string(&path).unwrap();
        register(&path, Path::new("/opt/cnh")).unwrap();
        assert_eq!(once, std::fs::read_to_string(&path).unwrap());
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn other_settings_and_hooks_survive() {
        let path = temp("merge");
        std::fs::write(
            &path,
            r#"{"model":"opus","hooks":{"Stop":[{"hooks":[{"type":"command","command":"/usr/bin/other"}]}]}}"#,
        )
        .unwrap();
        register(&path, Path::new("/opt/cnh")).unwrap();

        let root = read(&path);
        assert_eq!(root["model"], "opus");
        let stop = root["hooks"]["Stop"].as_array().unwrap();
        assert_eq!(stop.len(), 2, "the existing Stop hook is kept");
        assert_eq!(stop[0]["hooks"][0]["command"], "/usr/bin/other");
        assert_eq!(stop[1]["hooks"][0]["command"], "/opt/cnh");
        assert!(
            path.with_extension("json.bak").exists(),
            "the original is backed up"
        );
        std::fs::remove_file(&path).unwrap();
    }

    /// A settings file that cannot be read must not be mistaken for an absent
    /// one, which would rewrite it with only the hook entries.
    #[test]
    fn an_unreadable_settings_file_is_refused() {
        let path = temp("unreadable");
        std::fs::create_dir_all(&path).unwrap();
        assert!(register(&path, Path::new("/opt/cnh")).is_err());
        std::fs::remove_dir(&path).unwrap();
    }

    /// The same binary installed under another path is recognised, so a second
    /// run adds nothing.
    #[test]
    fn a_moved_binary_is_recognised() {
        let path = temp("moved");
        let _ = std::fs::remove_file(&path);
        register(&path, Path::new("/opt/cnh/claude-notif-hook")).unwrap();
        let once = std::fs::read_to_string(&path).unwrap();
        register(&path, Path::new("/usr/local/bin/claude-notif-hook")).unwrap();
        assert_eq!(once, std::fs::read_to_string(&path).unwrap());
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn malformed_settings_are_refused() {
        let path = temp("broken");
        std::fs::write(&path, "not json").unwrap();
        assert!(register(&path, Path::new("/opt/cnh")).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "not json");
        std::fs::remove_file(&path).unwrap();
    }
}
