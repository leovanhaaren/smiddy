# Plugins

Only enable trusted code. Plugins run as you, can read session events and can affect requests and tool execution. There is no sandbox. Child environments inherit only `PATH`, `HOME`, `USER`, `LOGNAME`, `LANG`, `TMPDIR` and `SHELL`. Only the config directory's `plugins.toml` is read, never a project manifest. The default has no enabled entries.

Copy [duration.py](examples/duration.py) into the config directory. Add this to `plugins.toml`, adjusting the absolute Python 3 executable if needed:

```toml
[[plugin]]
name = 'duration'
command = ['/usr/bin/python3', '-I', 'duration.py']
```

Run `smiddy plugins reload`, then send a message with `smiddy --provider sim`. Look for `durations.jsonl` beside the script and `plugin_record` in Inspector or `smiddy log --session 1 --json`. The example measures committed timestamps in microseconds. It needs both ends of a turn, so missed notifications or a reload mid-turn can leave a gap.

Reload replaces all plugins, including their in-memory state and pending work. Stop and reload discard undelivered notifications without counting them as overflow. Exit on stdin EOF. If the daemon is killed abruptly, a stalled plugin may outlive it and require manual cleanup. Do it between turns. Remove the entry and reload to turn it off. A config parse error leaves the previous set running; an individual plugin failure disables just that plugin. Startup failures appear in session 1. Drop counts appear in the session that lost notifications; hook failures appear as `plugin_disabled` in the affected session. Reload to retry.

For an in-process example add `[[plugin]]` with `name = 'audit'` and `builtin = 'audit'` instead of `command`. It counts notifications, adds “Audit enabled.” to native requests, offers `audit_echo` (description in `tools/audit_echo.md`) and reports its count and last session/sequence via `smiddy plugins run audit_stats ''`.

## No-commit guard

This opt-in plugin adds one instruction to native requests, not Claude Code sessions:

> Never run git commit or git push unless the user explicitly asks for it.

This is not enforcement. The model can ignore it and the bash tool can still run git.

Run `smiddy status` to initialize the [config directory](README.md) (`$SMIDDY_HOME/.config` if set).
Copy [no-git-publish.py](examples/no-git-publish.py) there and append this to its `plugins.toml`, adjusting the absolute Python 3 path if needed:

```toml
[[plugin]]
name = 'no-git-publish'
command = ['/usr/bin/python3', '-I', 'no-git-publish.py']
```

Run `smiddy plugins reload`, then send a message with `smiddy --provider sim`.
In Inspector (Ctrl+T) or `smiddy log --session 1 --json` (use your session number), find the `no-git-publish` plugin_record.
It shows the rule and the system prompt hash; its payload's `seq` points to the matching `attempt_started` event.

Without a plugin, add the same instruction to `prompts/system.md` in the config directory.

## External protocol v1

One long-lived child per entry, working directory set to the config directory, no shell expansion. Read one UTF-8 JSON object per LF from stdin and flush exactly one JSON line on stdout. No unsolicited messages. Stderr is discarded. Requests are at most 1 MiB and responses at most 64 KiB including LF. Echo `v` and `id`. The first exchange registers hooks; all result fields below are optional:

```jsonl
{"v":1,"id":1,"method":"hello","params":{}}
{"v":1,"id":1,"result":{"on_event":true,"before_request":true,"tools":{"echo_text":"Echo text"},"commands":["greet"]}}
```

Names use 1-64 ASCII letters, digits, underscores or hyphens. Up to 16 plugin entries in `plugins.toml`. Don't shadow native tools or duplicate registrations.

| Method | `params` | `result` |
|---|---|---|
| `on_event` | Committed live event in log format, in session `seq` order. No history, replay or `plugin_*` feedback. Blob-backed settlements also include `has_calls`. | `null` to acknowledge or a flat object to log as `plugin_record` referencing the source sequence. |
| `before_request` | `session`, `turn`, `step` | String appended once to the system prompt for this step. Retries reuse the logged snapshot. |
| `tools` | `session`, `name`, `args` with one string field `text` | String tool result. Effects are treated as unsafe to repeat. |
| `commands` | `name`, `input` from `smiddy plugins run NAME INPUT` | String printed as JSON. |

With native request hooks, `request_preparing` saves the accepted turn before waiting. A crash here can rerun `before_request`, so keep that hook free of side effects. `attempt_started` stores the final request. Claude Code owns its own requests and tools. Observers still receive its events.

Set top-level `timeout_ms` (default 1000, range 1-30000) and `queue_capacity` (default 64, range 1-1024) before any `[[plugin]]`. One second bounds a local exchange without waiting on a slow service. `hello`, `before_request`, `tools` and `commands` also have a 3 s ceiling to fit daemon RPCs. Each plugin has separate pending event and request queues of this capacity, plus one exchange in flight. At ten batches per second 64 notifications absorb several seconds of one stream without unbounded growth. Requests take priority; a full request queue rejects new calls as busy, never evicting accepted ones. Event overflow drops oldest pending events and logs the count as `plugin_dropped` when the worker advances or stops. A timeout, protocol violation or exit disables the plugin, not the turn.

`smiddy bench plugins` compares typing p95 for none, healthy and stalled observers on the same simulated four-stream workspace. It uses a 30 s observer timeout to keep the stall active throughout sampling. The 10% comparison is provisional, not a calibrated budget.
