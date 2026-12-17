# Smiddy scenario catalog

Each row adds a journey to rerun on later stories.
From a fresh clone at the target revision, run `CARGO_TARGET_DIR=target cargo build --release` and use a new `export SMIDDY_HOME=$(mktemp -d)` per row.
Keep that home for the entire row, then run `target/release/smiddy daemon stop` before removing it.

| ID | Scenario | Builds on | Last passed | Found |
| --- | --- | --- | --- | --- |
| Q1 | Chat survives closing the window | - | S12 c3e7195 | - |
| Q2 | Trace a streamed reply | Q1 | S12 c3e7195 | - |
| Q3 | Reschedule lunch and verify the edit | Q1, Q2 | S12 c3e7195 | - |
| Q4 | Keep a lunch draft while planning travel | Q1 | S12 c3e7195 | - |
| Q5 | Hand lunch planning to a second provider | Q1, Q4 | S12 c3e7195 | - |
| Q6 | Observe external tools and continue the conversation | Q3, Q5 | S12 c3e7195 | - |
| Q7 | Check response time against the event log | Q2, Q3 | S12 c3e7195 | - |
| Q8 | smiddy adds a model picker, rebuilds and upgrades itself | Q3 | not yet (picker built and switched; version and 80-column checks open) | explabs tool-call index bug (fixed in S5); commits without being asked |
| Q9 | Pick a model from the /model picker | Q1, Q5 | S12 c3e7195 | - |
| Q10 | Identify an uncommitted rebuild after upgrade | Q1 | S10 7ce7159 | - |
| Q11 | Reload an open chat without losing drafts | Q4, Q10 | S11 fd32486 | - |
| Q12 | Keep status and quit visible in narrow windows | Q2, Q4, Q9 | S12 c3e7195 | - |

### Q1

Offline, default simulator, fresh home. Run `target/release/smiddy --provider sim`, type `hello` and press Enter. Wait for `Hello, world!`, press Ctrl+C and run the same command again. Expect the greeting and reply restored once each.

### Q2

Offline. In a fresh home run `target/release/smiddy --provider sim`, send `hello` and wait for the full greeting to settle. Press Ctrl+T, Right three times and Down twice. Expect a paused Inspector showing the first chunk batch and timed `Hello, ` text. Right opens the raw event with deltas. Esc returns to the same conversation.

### Q3

Offline, fresh home and empty disposable project directory. Prepare this scripted simulator (Python 3); these real tools run without confirmation:

```sh
mkdir -p "$SMIDDY_HOME/.config"
printf 'Lunch at noon\n' > invite.txt
python3 - "$SMIDDY_HOME/.config/sim.json" <<'PY'
import json, sys
calls = [
    ("read", dict(path="invite.txt")),
    ("edit", dict(path="invite.txt", oldText="noon", newText="one")),
    ("bash", dict(command="grep -Fx 'Lunch at one' invite.txt"))
]
tools = [dict(index=i, id=f"call{i}", function=dict(name=name, arguments=json.dumps(args)))
         for i, (name, args) in enumerate(calls)]
steps = [[dict(choices=[dict(delta=dict(tool_calls=tools), finish_reason="tool_calls")])],
         [dict(choices=[dict(delta=dict(content="Check the invitation."), finish_reason="stop")])]]
with open(sys.argv[1], "w") as out:
    json.dump(steps, out)
PY
```

Run the built binary with `--provider sim` from that directory. Send `Move lunch to one and check the invite`, wait for the reply, then press Ctrl+O. Expect read, edit and bash, with `Lunch at one` in the check output and in invite.txt.

### Q4

Offline, fresh home. Run the built binary with `--provider sim`. Send `Lunch plan` and wait for the full greeting. Type `Book patio` without submitting. Esc opens Workspace; press n and send `Travel plan`. After the greeting, press Esc. Expect two separate sessions. Press o to open the oldest pending outcome, then Enter to focus its composer. Expect the lunch chat with its unsent draft, not the travel prompt.

### Q5

Offline, fresh home. From a disposable directory prepare a loopback-only reviewer (Python 3):

```sh
mkdir -p "$SMIDDY_HOME/.config"
cat > demo.py <<'PY'
import http.server, json, os, pathlib, subprocess, sys, threading
class Desk(http.server.BaseHTTPRequestHandler):
    def log_message(self, *args): pass
    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers['Content-Length'])))
        history = [m.get("content") for m in body["messages"]]
        ok = "Lunch plan" in history and "Hello, world!" in history and body["model"] == "review"
        reply = "Lunch context received." if ok else "Missing context."
        chunk = dict(choices=[dict(delta=dict(content=reply), finish_reason="stop")])
        self.send_response(200)
        self.send_header("Content-Type","text/event-stream")
        self.end_headers()
        self.wfile.write(f"data: {json.dumps(chunk)}\n\ndata: [DONE]\n\n".encode())
with http.server.HTTPServer(("127.0.0.1",0), Desk) as server:
    config = pathlib.Path(os.environ["SMIDDY_HOME"], ".config", "providers.toml")
    config.write_text(f'[desk]\nauth_env="DEMO_API_KEY"\nmodel="review"\nbase_url="http://127.0.0.1:{server.server_port}"\n')
    threading.Thread(target=server.serve_forever,daemon=True).start()
    os.environ["DEMO_API_KEY"] = "offline"
    sys.exit(subprocess.call([sys.argv[1],"--provider","sim"]))
PY
```

Run `python3 demo.py path/to/smiddy` with the built binary. Send `Lunch plan` and wait for the full greeting. Submit `/model desk:review`, then `Check context`. Expect `Lunch context received.` only if the previous prompt and reply arrived. Submit `/model sim`, send `Back` and expect a second greeting with history intact.

### Q6

Offline only. From the clone, with a fresh home, isolate the shipped test double as the only executable on the provider path:

```sh
cp tests/common/claude "$SMIDDY_HOME/claude"
chmod 700 "$SMIDDY_HOME/claude"
demo() (
  app="$PWD/target/release/smiddy"
  cd "$SMIDDY_HOME" || exit 1
  env -i HOME="$PWD" SMIDDY_HOME="$PWD" PATH="$PWD" "$app" --provider claude-code
)
```

Run `demo`. Send `Check the invitation`. After `Finished.`, press Ctrl+O to inspect the observed write and external result. Send `Double check` and expect two completed turns. Quit. Confirm a continuation using `grep -q -- --resume "$SMIDDY_HOME/calls"` and no local write using `test ! -e "$SMIDDY_HOME/forbidden"`.

### Q7

Offline. In a fresh clone and home enable the trusted duration example (Python 3, unsandboxed):

```sh
cfg="$SMIDDY_HOME/.config"
mkdir -p "$cfg"
cp examples/duration.py "$cfg/"
printf "[[plugin]]\nname='duration'\ncommand=['%s','-I','duration.py']\n" "$(command -v python3)" > "$cfg/plugins.toml"
target/release/smiddy plugins reload
```

Start `target/release/smiddy --provider sim`, send `Time the lunch reply`, wait for the full greeting and open Ctrl+T. Expand the turn, step and attempt with Right. Select `plugin_record` and open its raw details. Expect a positive `duration_us` equal to the single entry in `$cfg/durations.jsonl`.

### Q8

Live, not yet run here. In an isolated checkout with a separately approved live provider, ask smiddy to add a model picker, rebuild and upgrade itself. Verify the picker works and the conversation continues after the handoff. Separate live runner only.

### Q9

Offline, fresh home and `providers.toml` with one loopback entry as in Q5 (no keys needed to list). Run `target/release/smiddy --provider sim`, type `/model` and press Enter. Expect every configured `provider:model` plus `sim` with `(current)` on sim. Move with Down, Up, j and k; Esc closes with the header unchanged and the `/model` draft kept. Clear the draft, reopen, select the loopback entry with Enter and send `Check context`; expect its reply. Reopen, pick `sim`, send `Back` and expect `Hello, world!` with history intact. Type `jk on x / ok` with the picker closed and expect it unchanged. At 80x24 expect readable picker rows.

### Q10

Offline, fresh clean clone without a build ID override. Run `target/release/smiddy --provider sim`, send `Check lunch build`, wait for the greeting and quit with Ctrl+C. Run `target/release/smiddy status`, append `Lunch rehearsal` to README.md without committing, then `cargo build --release` and `target/release/smiddy daemon upgrade target/release/smiddy`. Expect stderr to show the original version with short Git revision, an arrow and the same ID with `.dirty` appended. Both stdout and a new status check show the dirty version.

### Q11

Offline, fresh home. Copy the clean release to `target/original`, then `SMIDDY_BUILD_ID=lunch-demo cargo build --release`. Start `target/original --provider sim`, send `Lunch plan`, wait for the full greeting and type `Book patio` without submitting. In another terminal in the same clone with the same SMIDDY_HOME, run `target/original daemon upgrade target/release/smiddy`. Expect a lunch-demo notice in the idle chat. Press Ctrl+R. The notice disappears; the greeting and draft survive. Append ` today`, send and expect a second greeting.

### Q12

Offline, fresh home. Run `target/release/smiddy --provider sim` in an 80x24 terminal. Send `Lunch plan`, wait for `Hello, world!` and open `/model` with Enter. Cancel with Esc, clear the six-character draft and press Esc for Workspace. Press Ctrl+T for Inspector. At each view expect the finished status and complete `^C quit` hint. Return with Esc then Enter, resize to 60x20 and revisit all four views without sending again. Expect the same status, intact quit hint and conversation.
