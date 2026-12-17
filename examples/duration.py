"""Smiddy v1 observer. Run with Python 3; paths relative to the config directory."""
import json
import sys

starts = {}
for line in sys.stdin:
    request = json.loads(line)
    result = None
    if request["method"] == "hello":
        result = {"on_event": True}
    else:
        event = request["params"]
        key = event["session"], event["turn"]
        kind = event["event"]
        if kind == "user":
            starts[key] = event["ts"]
        elif key in starts and (
            kind in ("turn_cancelled", "attempt_failed", "turn_failed", "claude_uncertain")
            or (kind == "attempt_settled" and not event.get("has_calls") and "calls" not in event["payload"])
        ):
            result = dict(session=key[0], turn=key[1], duration_us=event["ts"] - starts.pop(key))
            with open("durations.jsonl", "a", encoding="utf-8") as log:
                print(json.dumps(result), file=log)
    print(json.dumps({"v": 1, "id": request["id"], "result": result}), flush=True)
