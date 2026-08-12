use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const MAX_AGE_SECS: u64 = 24 * 3600;
/// Give up on a lock held this long: its owner died before releasing it.
const LOCK_STALE: Duration = Duration::from_secs(5);
const LOCK_ATTEMPTS: u32 = 200;
const LOCK_WAIT: Duration = Duration::from_millis(5);

/// True when `key` was used within `window` seconds.
pub fn is_marked(key: &str, window: u64) -> bool {
    with_state(|map| fresh(map, key, window)).unwrap_or(false)
}

/// Records `key`.
pub fn mark(key: &str) {
    let _ = with_state(|map| {
        map.insert(key.to_string(), now());
    });
}

/// Forgets `key`, so the next `is_marked` reports it as new.
pub fn clear(key: &str) {
    let _ = with_state(|map| {
        map.remove(key);
    });
}

/// Forgets every key starting with `prefix`.
pub fn clear_prefix(prefix: &str) {
    let _ = with_state(|map| {
        map.retain(|k, _| !k.starts_with(prefix));
    });
}

/// Whether any key starting with `prefix` was marked within `window` seconds.
pub fn any_marked_with_prefix(prefix: &str, window: u64) -> bool {
    with_state(|map| {
        let now = now();
        map.iter()
            .any(|(k, ts)| k.starts_with(prefix) && age(*ts, now).is_some_and(|age| age < window))
    })
    .unwrap_or(false)
}

fn fresh(map: &HashMap<String, u64>, key: &str, window: u64) -> bool {
    let now = now();
    map.get(key)
        .and_then(|ts| age(*ts, now))
        .is_some_and(|age| age < window)
}

/// Seconds since `ts`, or `None` for a mark from the future, which a clock
/// moved backwards leaves behind.
fn age(ts: u64, now: u64) -> Option<u64> {
    now.checked_sub(ts)
}

/// Runs `f` over the stored marks under an exclusive lock, then saves them.
/// Every failure yields `None`, which each caller reads as "not marked", so a
/// broken state file lets a push through.
fn with_state<T>(f: impl FnOnce(&mut HashMap<String, u64>) -> T) -> Option<T> {
    let path = state_path()?;
    let _lock = Lock::acquire(&path)?;

    let mut map: HashMap<String, u64> = std::fs::read_to_string(&path)
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default();
    let now = now();
    map.retain(|_, ts| age(*ts, now).is_some_and(|age| age < MAX_AGE_SECS));

    let out = f(&mut map);
    save(&path, &map)?;
    Some(out)
}

/// Writes through a temporary file, so a reader never sees half a state.
fn save(path: &Path, map: &HashMap<String, u64>) -> Option<()> {
    let text = serde_json::to_string(map).ok()?;
    let temp = with_suffix(path, ".new");
    write_private(&temp, &text)?;
    std::fs::rename(&temp, path).ok()
}

fn write_private(path: &Path, text: &str) -> Option<()> {
    use std::io::Write;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path).ok()?;
    file.write_all(text.as_bytes()).ok()
}

/// An exclusive lock held for as long as the value lives.
struct Lock(PathBuf);

impl Lock {
    fn acquire(state: &Path) -> Option<Lock> {
        let path = with_suffix(state, ".lock");
        for _ in 0..LOCK_ATTEMPTS {
            match std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)
            {
                Ok(_) => return Some(Lock(path)),
                Err(_) => {
                    if held_too_long(&path) {
                        let _ = std::fs::remove_file(&path);
                        continue;
                    }
                    std::thread::sleep(LOCK_WAIT);
                }
            }
        }
        None
    }
}

fn held_too_long(lock: &Path) -> bool {
    std::fs::metadata(lock)
        .and_then(|m| m.modified())
        .map(|t| t.elapsed().unwrap_or_default() > LOCK_STALE)
        .unwrap_or(false)
}

impl Drop for Lock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// `$XDG_RUNTIME_DIR` when the session provides one, and a directory of the
/// user's own otherwise, both kept to the owner.
fn state_path() -> Option<PathBuf> {
    let dir = match std::env::var("XDG_RUNTIME_DIR") {
        Ok(dir) if !dir.is_empty() => PathBuf::from(dir),
        _ => cache_dir()?,
    };
    std::fs::create_dir_all(&dir).ok()?;
    restrict_dir(&dir);
    Some(dir.join("claude-notif-hook.json"))
}

fn cache_dir() -> Option<PathBuf> {
    let base = match std::env::var("XDG_CACHE_HOME") {
        Ok(dir) if !dir.is_empty() => PathBuf::from(dir),
        _ => PathBuf::from(std::env::var("HOME").ok()?).join(".cache"),
    };
    Some(base.join("claude-notif"))
}

#[cfg(unix)]
fn restrict_dir(dir: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
}

#[cfg(not(unix))]
fn restrict_dir(_dir: &Path) {}

#[cfg(test)]
mod tests {
    use super::*;

    /// Drives the stored map directly: the public calls read the real state
    /// file, which the whole test binary shares.
    fn check(map: &mut HashMap<String, u64>, key: &str, window: u64, now: u64) -> bool {
        let dupe = map
            .get(key)
            .and_then(|ts| age(*ts, now))
            .is_some_and(|age| age < window);
        if !dupe {
            map.insert(key.to_string(), now);
        }
        dupe
    }

    #[test]
    fn repeats_inside_the_window_are_dropped() {
        let mut map = HashMap::new();
        assert!(!check(&mut map, "b:s:p:perm", 10, 1000));
        assert!(check(&mut map, "b:s:p:perm", 10, 1005));
        assert!(!check(&mut map, "b:s:p:perm", 10, 1011));
        assert!(!check(&mut map, "other", 10, 1005));
    }

    /// The ready push happens once per prompt: the idle ping ~60s later is a
    /// repeat, and the next prompt clears the mark.
    #[test]
    fn ready_is_once_per_prompt() {
        let mut map = HashMap::new();
        assert!(!check(&mut map, "r:sess", 1800, 1000));
        assert!(check(&mut map, "r:sess", 1800, 1060));
        map.remove("r:sess");
        assert!(!check(&mut map, "r:sess", 1800, 1100));
    }

    /// A clock moved backwards leaves marks dated in the future; treating them
    /// as fresh would mute the session for as long as the skew lasts.
    #[test]
    fn a_mark_from_the_future_counts_as_expired() {
        assert_eq!(age(2_000, 1_000), None);
        let mut map = HashMap::new();
        map.insert("r:sess".to_string(), 2_000);
        assert!(!check(&mut map, "r:sess", 1800, 1_000));
    }

    #[test]
    fn concurrent_marks_all_survive() {
        let dir = std::env::temp_dir().join(format!("cnh-lock-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let threads: Vec<_> = (0..16)
            .map(|i| {
                let path = dir.join("state.json");
                std::thread::spawn(move || {
                    let _lock = Lock::acquire(&path).expect("lock");
                    let mut map: HashMap<String, u64> = std::fs::read_to_string(&path)
                        .ok()
                        .and_then(|t| serde_json::from_str(&t).ok())
                        .unwrap_or_default();
                    map.insert(format!("a:s:{i}"), 1);
                    save(&path, &map).expect("save");
                })
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
        let map: HashMap<String, u64> =
            serde_json::from_str(&std::fs::read_to_string(dir.join("state.json")).unwrap())
                .unwrap();
        assert_eq!(map.len(), 16, "every mark survived the concurrent writes");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_stale_lock_is_taken_over() {
        let dir = std::env::temp_dir().join(format!("cnh-stale-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let state = dir.join("state.json");
        let lock = with_suffix(&state, ".lock");
        std::fs::write(&lock, "").unwrap();
        let old = SystemTime::now() - Duration::from_secs(60);
        std::fs::File::open(&lock)
            .unwrap()
            .set_modified(old)
            .unwrap();
        assert!(Lock::acquire(&state).is_some(), "the stale lock is removed");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
