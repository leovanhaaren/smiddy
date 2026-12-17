"""Smiddy v1 plugin: ask native models not to commit or push unprompted."""
import json
import sys

RULE = "Never run git commit or git push unless the user explicitly asks for it."
answered = set()

for line in sys.stdin.buffer:
    request = json.loads(line)
    method = request["method"]
    params = request["params"]
    result = None
    if method == "hello":
        result = {"before_request": True, "on_event": True}
    else:
        key = params["session"], params["turn"], params["step"]
        if method == "before_request":
            # A crash can repeat this hook. Keep only an in-memory correlation key.
            answered.add(key)
            result = RULE
        elif method == "on_event" and key in answered:
            if params["event"] == "attempt_started":
                answered.remove(key)
                payload = params["payload"]
                if "base_system" in payload:
                    result = {"rule": RULE, "system": payload["system"]}
            elif params["event"] in ("turn_cancelled", "turn_failed"):
                answered.remove(key)
    print(json.dumps({"v": 1, "id": request["id"], "result": result}), flush=True)
