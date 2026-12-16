#!/usr/bin/env python3
"""Stands in for claude and codex. Each answer comes from a queue of files the test wrote:
$FAKE/<kind>.<n>.json is the n-th answer of that kind; without one a harmless default is given.
$FAKE/work.<n>.sh runs in the project before the n-th developer answer."""
import json, os, subprocess, sys

fake = os.environ["FAKE"]
args = sys.argv[1:]
codex = os.path.basename(sys.argv[0]) == "codex"
prompt = sys.stdin.read()
if codex:
    schema = json.load(open(args[args.index("--output-schema") + 1]))
    session = args[args.index("resume") + 1] if "resume" in args else None
else:
    schema = json.loads(args[args.index("--json-schema") + 1])
    session = args[args.index("--resume") + 1] if "--resume" in args else None
fields = set(schema["properties"])
kinds = {"result": "work", "blockers": "review", "design": "design", "accept": "decision",
         "action": "final", "answer": "answer", "reply": "reply", "items": "groom", "plan": "help"}
kind = next(k for f, k in kinds.items() if f in fields)
n = 1
while True:
    try:
        os.close(os.open(f"{fake}/{kind}.{n}.prompt", os.O_CREAT | os.O_EXCL | os.O_WRONLY))
        break
    except FileExistsError:
        n += 1
with open(f"{fake}/{kind}.{n}.prompt", "w") as f:
    f.write(f"session={session}\n{prompt}")
session = session or f"{kind}-session-{n}"
# Claude reports the cost of the whole session, not of one turn.
with open(f"{fake}/{session}.turns", "a") as f:
    f.write(".")
cost = 0.25 * os.path.getsize(f"{fake}/{session}.turns")

def say(value):
    print(json.dumps(value), flush=True)

say({"type": "thread.started", "thread_id": session} if codex
    else {"type": "system", "subtype": "init", "session_id": session})
script = f"{fake}/{kind}.{n}.sh"
if os.path.exists(script):
    subprocess.run(["sh", "-e", script], check=True)
memory = {"memory_add": [], "memory_remove": []}
answer = {
    "work": {"result": "done", "sentence": f"Work {n} is done.", "demo": f"Demo {n}.", "blocked_on": None},
    "review": {"blockers": [], "follow_ups": []},
    "design": {"design": "Keep it small.", "sentence": "A small change.", "complexity": None, "owner_question": None},
    "decision": {"accept": True, "sentence": "It meets the goal.", "findings": [], "plan": None,
                 "summary": "The user can do it now.", "follow_ups": []},
    "final": {"action": "stop", "sentence": "The approach does not work.", "summary": None, "replacement": None},
    "answer": {"answer": "Do it the simple way.", "owner_question": None},
    "reply": {"reply": "Understood.", "tell_developer": False, "note": None, "unblock": False},
    "groom": {"items": [], "sentence": "Nothing to do."},
    "help": {"plan": "Delete the extra code.", "sentence": "The approach was too big."},
}[kind]
if "memory_add" in fields:
    answer |= memory
path = f"{fake}/{kind}.{n}.json"
if os.path.exists(path):
    answer |= json.load(open(path))
text = json.dumps(answer)
if codex:
    say({"type": "item.completed", "item": {"type": "agent_message", "text": text}})
    say({"type": "turn.completed", "usage": {"input_tokens": 100, "cached_input_tokens": 40, "output_tokens": 10}})
else:
    say({"type": "assistant", "message": {"content": [{"type": "text", "text": f"Thinking about {kind}."}],
         "usage": {"input_tokens": 100}}})
    say({"type": "result", "subtype": "success", "is_error": False, "structured_output": answer,
         "total_cost_usd": cost, "usage": {"input_tokens": 100, "cache_read_input_tokens": 50, "output_tokens": 10}})
