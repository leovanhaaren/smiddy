# smiddy

Run `smiddy` in the project directory.
The daemon uses the submitting client's working directory for relative paths and shell commands.
**Use only with trusted projects and providers.**
Tools run as you, without confirmation or sandboxing.
File contents and shell output enter the session log and subsequent model requests.
Keep credentials out of the workspace, prompts, tool descriptions and shell environment.
Use a fresh `SMIDDY_HOME` to isolate a session.

On startup the daemon creates missing files in `$SMIDDY_HOME/.config` (otherwise `$XDG_CONFIG_HOME/smiddy` or `~/.config/smiddy`).
Edit `config.toml`, `providers.toml`, `prompts/system.md` and `tools/{read,write,edit,bash}.md` there.
**Reload:** submit a new turn. Steps and retries within a turn keep its original settings.
After changing the environment (including `EXPLABS_API_KEY`), run `smiddy daemon restart`.
The default provider is explabs; `smiddy --provider sim` works offline.
For scripted sim, put an array of steps in `sim.json` in that config directory.
Each step is an array of Chat Completions stream packets, without SSE framing.
Scripted calls execute real tools. In contrast, `smiddy replay --session 1 --provider sim` only replays recorded events.

- Ctrl+O toggles tool details. Ctrl+T opens Inspector; right opens a node and Esc returns.
- Read and edit expect UTF-8 files up to 1 MiB. Edit needs one exact match.
  Bash returns up to 1 MiB of combined output. Background jobs in its process group end with the call.
- Restart retries interrupted model requests (default `retry_cap = 2`) and can repeat reads.
  An unfinished write, edit or bash reports `interrupted: outcome unknown` instead of replaying.
  Inspect the actual files and processes before requesting another change.
  `smiddy daemon stop` interrupts running bash groups; a hard crash can leave descendants alive.
