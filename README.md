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
After changing the environment (including `EXPLABS_API_KEY`), run `smiddy daemon restart`.
The default provider is explabs; `smiddy --provider sim` works offline.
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
- Ctrl+O toggles tool details. Ctrl+T opens Inspector; right opens a node and Esc returns.
- Read and edit expect UTF-8 files up to 1 MiB. Edit needs one exact match.
  Bash returns up to 1 MiB of combined output. Background jobs in its process group end with the call.
- Set `max_steps` in config.toml to limit model steps per turn (default 50).
  At the limit smiddy finishes the requested tools but makes no further request.
- Write and edit replace regular files by rename. Existing permission bits are copied, not ownership, extended attributes or hard links.
  A crash may leave a temporary sibling named `.smiddy-*`.
- Restart retries interrupted model requests (default `retry_cap = 2`) and can repeat reads.
  An unfinished write, edit or bash reports `interrupted: outcome unknown` instead of replaying.
  Calls in the batch that never started may still run after restart.
  Inspect the actual files and processes before requesting another change.
  `smiddy daemon stop` interrupts running bash groups; a hard crash can leave descendants alive.
