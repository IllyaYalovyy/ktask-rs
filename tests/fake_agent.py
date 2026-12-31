#!/usr/bin/env python3
"""Stands in for claude and codex. Each answer comes from a queue of files the test wrote:
$FAKE/<kind>.<n>.json is the n-th answer of that kind; without one a harmless default is given.
$FAKE/<kind>.<n>.limit makes that turn of claude end at its usage limit, which resets at the time in
the file.
$FAKE/work.<n>.sh runs in the project before the n-th developer answer.
$FAKE/work.<n>.command.<m> is the m-th command that it runs like a real agent, with its output in
$FAKE/work.<n>.output.<m>."""
import json, os, re, subprocess, sys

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
lead = "memory_add" in fields
if lead:
    kind = re.findall(r"^Return `(\w+)` with ", prompt, re.M)[-1]
else:
    # Each review has answers of its own: review for the result and for a repair, then
    # code-review, architecture-review and tests-review.
    focus = re.match(r"You are an independent reviewer of the (\w+)", prompt)
    focus = "review" if not focus or focus[1] == "result" else f"{focus[1]}-review"
    kind = ("version" if prompt.startswith("You are the developer making the final version check")
            else "telegram" if fields == {"sentence"} else "work" if "result" in fields else "operator" if "action" in fields
            else "tidy" if "remove" in fields else "summary" if "asked" in fields else focus)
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

def say(value):
    print(json.dumps(value), flush=True)

say({"type": "thread.started", "thread_id": session} if codex
    else {"type": "system", "subtype": "init", "session_id": session})
limit = f"{fake}/{kind}.{n}.limit"
if os.path.exists(limit):
    say({"type": "rate_limit_event", "rate_limit_info": {"status": "rejected", "resetsAt": int(open(limit).read())}})
    say({"type": "result", "subtype": "success", "is_error": True, "result": "You've hit your Fable limit"})
    sys.exit(1)
script = f"{fake}/{kind}.{n}.sh"
if os.path.exists(script):
    subprocess.run(["sh", "-e", script], check=True)
m = 1
while os.path.exists(f"{fake}/{kind}.{n}.command.{m}"):
    command = open(f"{fake}/{kind}.{n}.command.{m}").read()
    say({"type": "item.started", "item": {"id": f"c{m}", "type": "command_execution", "command": command}} if codex
        else {"type": "assistant", "message": {"content": [{"type": "tool_use", "id": f"c{m}", "name": "Bash", "input": {"command": command}}]}})
    ran = subprocess.run(["bash", "-c", command], stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
    with open(f"{fake}/{kind}.{n}.output.{m}", "w") as f:
        f.write(ran.stdout)
    say({"type": "item.completed", "item": {"id": f"c{m}", "type": "command_execution", "command": command, "aggregated_output": ran.stdout}} if codex
        else {"type": "user", "message": {"content": [{"type": "tool_result", "tool_use_id": f"c{m}", "content": ran.stdout}]}})
    m += 1
# The version step retains the implementation's result unless the test says otherwise.
work_n = len([name for name in os.listdir(fake) if re.fullmatch(r"work\.\d+\.prompt", name)])
answer = {
    "version": {"result": "done", "sentence": f"Work {work_n} is done.", "demo": f"Demo {work_n}.", "blocked_on": None, "answers": [], "outside": None, "environment": []},
    "work": {"result": "done", "sentence": f"Work {n} is done.", "demo": f"Demo {n}.", "blocked_on": None, "answers": [], "outside": None, "environment": []},
    "telegram": {"sentence": "The queue is ready."},
    "operator": {"action": "wait", "sentence": "It has a reason to wait."},
    "tidy": {"sentence": "Everything stays.", "remove": []},
    "summary": {"asked": "", "summary": f"Summary {n}."},
    "review": {"blockers": [], "follow_ups": []},
    "code-review": {"blockers": [], "follow_ups": []},
    "architecture-review": {"blockers": [], "follow_ups": []},
    "tests-review": {"blockers": [], "follow_ups": []},
    "design": {"design": "Keep it small.", "sentence": "A small change.", "complexity": None, "owner_question": None},
    "decision": {"sentence": "The Lead has decided.", "findings": [], "missing": []},
    "final": {"action": "stop", "sentence": "The approach does not work.", "summary": None, "replacement": None},
    "report": {"summary": "The user has it now.", "sentence": "It is delivered.", "follow_ups": [], "edge_cases": [], "known_limits": []},
    "answer": {"answer": "Do it the simple way.", "owner_question": None},
    "reply": {"reply": "Understood.", "tell_developer": False, "note": None, "unblock": False, "tasks": [], "start": []},
    "groom": {"items": [], "sentence": "Nothing to do."},
    "learn": {"sentence": "Nothing in common."},
    "help": {"plan": "Delete the extra code.", "sentence": "The approach was too big."},
}[kind]
path = f"{fake}/{kind}.{n}.json"
if os.path.exists(path):
    answer |= json.load(open(path))
if kind == "summary" and any(tag in answer["asked"] for tag in ("{{owner_header}}", "{{last_owner_header}}")):
    # A journey can quote the owner's actual message header without depending on the clock.
    headers = re.findall(r"^\[owner · [^\]\n]+\]", prompt, re.M)
    answer["asked"] = answer["asked"].replace("{{owner_header}}", headers[0])
    answer["asked"] = answer["asked"].replace("{{last_owner_header}}", headers[-1])
if lead:
    answer = {**dict.fromkeys(fields), "memory_add": [], "memory_remove": [], kind: answer}
    for name in ("memory_add", "memory_remove"):
        answer[name] = answer[kind].pop(name, [])
text = json.dumps(answer)
if codex:
    say({"type": "item.completed", "item": {"type": "agent_message", "text": text}})
    say({"type": "turn.completed", "usage": {"input_tokens": 100, "cached_input_tokens": 40, "output_tokens": 10}})
else:
    say({"type": "assistant", "message": {"content": [{"type": "text", "text": f"Thinking about {kind}."}],
         "usage": {"input_tokens": 100}}})
    say({"type": "result", "subtype": "success", "is_error": False, "structured_output": answer,
         "usage": {"input_tokens": 100, "cache_read_input_tokens": 50, "output_tokens": 10}})
