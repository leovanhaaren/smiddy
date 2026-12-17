# smiddy

Run `smiddy` in the project directory.
The daemon uses the submitting client's working directory for relative paths and shell commands.
**Use only with trusted projects and providers.**
Tools run as you, without confirmation or sandboxing.
Absolute paths, parent paths and shell commands can reach files outside the project.
File contents and shell output enter the session log and subsequent model requests.
Keep credentials out of the workspace, prompts, tool descriptions and shell environment.
Use a fresh `SMIDDY_HOME` to isolate a session.

On startup the daemon creates missing files in `$SMIDDY_HOME/.config` (otherwise `$XDG_CONFIG_HOME/smiddy` or `~/.config/smiddy`).
Edit `config.toml`, `providers.toml`, `prompts/system.md` and `tools/{read,write,edit,bash}.md` there.
**Reload:** submit a new turn. Steps and retries within a turn keep its original settings.
The default provider is explabs; `smiddy --provider sim` works offline.
For HTTP providers set the corresponding daemon environment variable (`EXPLABS_API_KEY`, `OPENROUTER_API_KEY` or `OPENCODE_API_KEY`).
Restart with `smiddy daemon restart` after environment changes.

To switch daemon builds, run `cargo build --release` then `smiddy daemon upgrade target/release/smiddy`.
Use only trusted binaries: `--self-test` uses fresh data but is not a sandbox.
A schema mismatch rejects the update before drain.
The daemon waits up to 10 seconds for a safe boundary, enough for short tool calls or streams without waiting indefinitely.
It resumes between tools or steps on the new build. Claude Code must finish; on timeout the old daemon continues.
The local reconnect target is 5 seconds after handoff, matching the daemon startup timeout.
Inside a bash tool, `scheduled` means verification starts after the tool result commits.
Check `smiddy status` for the running PID and `version`. Release builds include the Git commit (for example `0.1.0+8af2887`), with `.dirty` for tracked changes.
Debug builds and builds without Git metadata use the package version; set `SMIDDY_BUILD_ID` at build time to override either form.
Upgrade prints the old and new IDs on stderr and the new status JSON on stdout.
For a scheduled upgrade, check `smiddy log --session 0 --json` for the restart event's old `version` and candidate `next_version`, or a rejection.
After an upgrade to a different build ID, open windows show a notice if the selected daemon copy supports reload. Press Ctrl+R to keep your session, scroll position and unsent drafts.
If the new build cannot restore the window, it starts a plain sim session and leaves the private draft JSON for recovery. Look for the named file in the runtime directory (`$SMIDDY_HOME/.local/state`, otherwise `$XDG_RUNTIME_DIR/smiddy` or `~/.local/state/smiddy`), then remove it after recovery.
Automatic starts use the selected copy in the data directory, not a replacement of your installed CLI.
Use `smiddy daemon rollback` to restore the previous build even if the new one failed to start.

Plugins are off by default. See [Plugins](plugins.md) for the duration example, explicit `plugins.toml` loading, `smiddy plugins reload` and the JSONL protocol.
Bash tools do not inherit variables ending in `_API_KEY`; this is not a sandbox.

Start with `smiddy --provider openrouter` or type `/model opencode-go:claude-haiku-5-5` and press Enter in Assistant.
Use `/model explabs` to return to its default model.
Type `/model` alone and press Enter to pick from the `providers.toml` catalog (plus the free `sim` model): ↑↓ or j/k move, Enter switches, Esc returns to the `/model` draft.
The choice lasts for that session in this client until exit.
**The next HTTP provider receives the conversation, including native tool calls and results and settled Claude text.**

For Claude Code use a trusted installation on the daemon's PATH and sign in with `claude auth login`.
Choose `/model claude-code` or `smiddy --provider claude-code`.
Claude receives only the new prompt and keeps its own history for this session and directory.
After a successful turn, a normal follow-up on Claude Code continues the same ID with `--resume`.
The daemon passes through only PATH, HOME, USER, LOGNAME, LANG, TMPDIR and SHELL, not proxy or certificate overrides.
Its own permissions, prompts and tools apply, not smiddy's native tool settings.
Ctrl+O shows observed inputs and result previews; Ctrl+T opens the log.
Claude runs without provider keys or custom auth and endpoint overrides.
Billing may change. Smiddy stops on a reported overage unless `claude_allow_overage = true` in config.toml.
This cannot prevent charges or tool effects before notification.
After interruption, inspect the project before using `/resume <new prompt>` from the original directory.
The same applies after stopping with Workspace x. Smiddy never retries Claude automatically.
Resume requests the stored ID only; a killed CLI may not have saved its history. Start a new session if necessary.

See [providers.toml](providers.toml) for the shipped catalog. Existing files are never overwritten; copy missing tables into older configurations.
Each table names an uppercase `*_API_KEY` variable (never its value), HTTPS base URL and default model.
Map model IDs to `chat` (Bearer, appends `/chat/completions`) or `messages` (API key, appends `/v1/messages`, optional separate `messages_url`).
Without a models table the sole model uses Chat Completions.
Use `provider = "name:model"` in config.toml for a startup default.


For scripted sim, put an array of steps in `sim.json` in that config directory.
Each step is an array of Chat Completions stream packets, without SSE framing. Optional packet field `at_ms` sets its offset from step start.
Scripted calls execute real tools. In contrast, `smiddy replay --session 1 --provider sim` only replays recorded events.

- Start in Assistant. Enter sends, up/down moves between turns and Esc opens Workspace.
  There, j/k or up/down selects a session, Enter returns to its composer, n creates a session,
  / filters by number, prompt, status or outcome (Enter applies, Esc clears), and x stops the selected turn.
  PgUp/PgDn scroll long replies. Drafts and positions last until this client exits. Replay sessions are read only.
- A dot marks pending attention. In Workspace, o opens and acknowledges the oldest item across sessions, even outside a filter.
  Sending a follow-up acknowledges the latest visible outcome unless the session still has uncertain effects.
  Each turn gets one item: uncertain effects take priority over a later reply, then failure or a final answer.
  A reply ending in a question mark or cut off at the length limit is labeled "needs input".
  A stopped turn has no notification unless an effect is uncertain.
  Stopping cannot undo tools already started; inspect changes before resuming.
- In narrow windows (60-99 columns), hints shorten or drop before quit; the Assistant drops the repeated session number, model, then turn to keep status visible.
- Ctrl+O toggles tool details. Ctrl+T opens Inspector; right opens a node and Esc returns.
- Read and edit expect UTF-8 files up to 1 MiB. Edit needs one exact match.
  Bash returns up to 1 MiB of combined output. Background jobs in its process group end with the call.
- Set `max_steps` in config.toml to limit model steps per turn (default 50).
  At the limit smiddy finishes the requested tools but makes no further request.
- Write and edit replace regular files by rename. Existing permission bits are copied, not ownership, extended attributes or hard links.
  A crash may leave a temporary sibling named `.smiddy-*`.
- Restart retries interrupted HTTP and sim requests (default `retry_cap = 2`) and can repeat reads.
  An unfinished write, edit or bash reports `interrupted: outcome unknown` instead of replaying.
  Calls in the batch that never started may still run after restart.
  Inspect the actual files and processes before requesting another change.
  `smiddy daemon stop` interrupts running bash groups; a hard crash can leave descendants alive.
