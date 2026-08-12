# claude-notif-hook

Claude Code notifications on a phone without Google services.

Claude's mobile notifications travel over Firebase Cloud Messaging, which
requires Google Play Services, so on a de-Googled Android device they never
arrive. This hook delivers them through UnifiedPush: it publishes to an
[ntfy](https://docs.ntfy.sh) server, and the ntfy app on the phone raises the
notification.

```
Claude Code ──hook──▶ claude-notif-hook ──HTTP──▶ ntfy server ──▶ ntfy app
```

Requirements: a UnifiedPush client on the phone and an ntfy server

## Notifications

| Push | When |
|---|---|
| `Claude ready [dir]` + closing message | the turn ended with nothing left running |
| `Claude needs approval [dir]` (high priority) | a permission prompt is waiting |
| `Claude needs input [dir]` (high priority) | Claude asks for anything else |

`dir` is the basename of the session's working directory, which keeps several
sessions apart.

One push per prompt, and a session still running a background command or a
subagent stays quiet until it is waiting for you.

## Install

```sh
cargo install --path .
claude-notif-hook install
```

The first command puts the binary in `~/.cargo/bin`, the second writes
`~/.config/claude-notif/config.toml` and registers the hooks in
`~/.claude/settings.json`. `--settings PATH` points it at another file.

Then set `url` and `token` for your ntfy server:

```toml
url = "https://ntfy.example.com"
topic = "claude"
token = "tk_..."
```

On the phone:

1. Install **ntfy** from [F-Droid](https://f-droid.org/packages/io.heckel.ntfy/).
2. *Settings → Default server*: the same `url`. Under *Manage users*, add any
   username with the token as the password.
3. Subscribe to the same `topic`.
4. Set the app's battery usage to unrestricted and keep instant delivery on, so
   the connection survives
   [Doze](https://developer.android.com/training/monitoring-device-state/doze-standby).

## Uninstall

Delete the claude-notif-hook entries from `~/.claude/settings.json`, then
`cargo uninstall claude-notif-hook` and remove `~/.config/claude-notif`.

## Options

See [default-config.toml](default-config.toml).

| Key | Default | Meaning |
|---|---|---|
| `url`, `topic`, `token` | `http://127.0.0.1:2586`, `claude`, none | where to publish |
| `ready` | `true` | push when the conversation goes idle |
| `blocked` | `true` | push when Claude asks something |
| `body_max_len` | `180` | characters of the closing message in a ready push |
| `ready_window_secs` | `1800` | how long one ready push covers the same prompt |
| `working_window_secs` | `7200` | how long a session counts as busy after a turn ends on running work |
| `agent_window_secs` | `1800` | how long a subagent counts as running |
| `blocked_window_secs` | `10` | how long one push covers the same question |
| `link`, `link_base` | `true`, `claude://code` | tap-to-open link to the conversation |
| `timeout_secs` | `3` | HTTP timeout |

## License

AGPL-3.0-or-later. See [LICENSE](LICENSE).
