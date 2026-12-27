"""AGY test double for the ACP sessions exercised by bb."""
import json
import os
import sys
from pathlib import Path


def send(**message):
    print(json.dumps({"jsonrpc": "2.0", **message}), flush=True)


def previous_id(prompt):
    for line in prompt.splitlines():
        if line.startswith("Previous findings: "):
            try:
                return json.loads(line.removeprefix("Previous findings: "))[0]["id"]
            except (ValueError, KeyError, IndexError):
                return None
    return None


def response(prompt):
    if prompt.startswith("Build a concise factual map"):
        return {"summary": "map"}
    return {
        "comments": [
            {
                "id": previous_id(prompt),
                "title": os.getenv("TITLE") or ("two" if prompt.startswith("two") else "one"),
                "kind": "bug",
                "severity": "major",
                "file": "example.js",
                "line": 1,
                "sections": {"cause": "a", "effect": "b"},
                "suggestion": None,
            }
        ]
    }


next_session = 0
for line in sys.stdin:
    request = json.loads(line)
    method = request["method"]
    params = request.get("params", {})
    result = {}
    if method == "initialize":
        result = {"agentCapabilities": {"sessionCapabilities": {"fork": {}}}}
    if method in ("session/new", "session/fork", "session/resume"):
        if method == "session/resume":
            session = params["sessionId"]
        else:
            next_session += 1
            session = f"agy-{next_session}"
        result = {"sessionId": session}
        call = {"method": method, "sessionId": session}
        if "sessionId" in params:
            call["parent"] = params["sessionId"]
        with open(os.environ["RUN_LOG"], "a") as log:
            log.write(json.dumps(call) + "\n")
    if method == "session/prompt":
        prompt = params["prompt"][0]["text"]
        patches = next(
            line.split(": ", 1)[1]
            for line in prompt.splitlines()
            if line.startswith("comparison numbered patches")
        )
        if "+1 | const x=1" not in Path(json.loads(patches)[0]["file"]).read_text():
            sys.exit(2)
        send(
            method="session/update",
            params={
                "sessionId": params["sessionId"],
                "update": {
                    "sessionUpdate": "agent_message_chunk",
                    "content": {"type": "text", "text": json.dumps(response(prompt))},
                },
            },
        )
        result = {
            "stopReason": "end_turn",
            "usage": {"inputTokens": 20, "cachedReadTokens": 5, "outputTokens": 4},
        }
    if "id" in request:
        send(id=request["id"], result=result)
