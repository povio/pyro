#!/usr/bin/env python3
# PYRO-FAKE-CLAUDE: a stand-in for `claude -p --input-format stream-json --output-format stream-json`.
# It never calls a model and never touches the network. tests/threads_claude.rs refuses to start
# a session unless this marker is in the program it runs.
#
# Usage (the test factory adds these to the arguments the adapter passes):
#   --fake-scenario <file.json> --fake-record <file.jsonl>
#
# The record file gets one JSON object per line: {"start": {argv, cwd, pid, mcp_config}} first,
# then {"in": <every stdin message>}, {"answer": ...} for answers to its control requests, {"eof": true}.
#
# Scenario: {"init_on": "start"|"initialize"|"first_user", "session_id": "S1", "turns": [[step,...],...]}
# Turn n plays for the n-th user message that starts a turn (the last turn repeats). Steps:
#   {"emit": {...}}              write one line (the strings "$UUID" and "$CWD" are replaced)
#   {"raw": "text"}              write a line as it is (not JSON)
#   {"stderr": "text"}           write to stderr
#   {"exit": 3}                  leave at once
#   {"sleep": 0.2}               wait
#   {"until": "interrupt"}       read stdin until an `interrupt` control request came
#   {"until": "user"}            read stdin until one more user message came (a steer); it is recorded as {"steered": ...}
#   {"ask": {"id": "p1", "request": {...}, "allow": [steps], "deny": [steps], "error": [steps]}}
#                                write a control_request, wait for its control_response, play the branch
#   {"cancel": "p1"}             write a control_cancel_request
# Control requests from the host are answered with a success control_response (query.py:1012-1060 is the other side).
import json
import os
import sys
import time

args = sys.argv[1:]
scenario_path = record_path = None
mcp_config = None
i = 0
while i < len(args):
    if args[i] == "--fake-scenario":
        scenario_path = args[i + 1]
    elif args[i] == "--fake-record":
        record_path = args[i + 1]
    elif args[i] == "--mcp-config":
        try:
            with open(args[i + 1]) as f:
                mcp_config = json.load(f)
        except Exception as e:  # recorded, so a test can see it
            mcp_config = {"unreadable": str(e)}
    i += 1

scenario = json.load(open(scenario_path)) if scenario_path else {}
inbox = []
state = {"interrupted": False, "uuid": "", "inited": False}


def record(obj):
    if record_path:
        with open(record_path, "a") as f:
            f.write(json.dumps(obj) + "\n")


def out(obj):
    sys.stdout.write((obj if isinstance(obj, str) else json.dumps(obj)) + "\n")
    sys.stdout.flush()


def subst(x):
    if isinstance(x, str):
        return {"$UUID": state["uuid"], "$CWD": os.getcwd()}.get(x, x)
    if isinstance(x, list):
        return [subst(v) for v in x]
    if isinstance(x, dict):
        return {k: subst(v) for k, v in x.items()}
    return x


def init():
    if not state["inited"]:
        state["inited"] = True
        out({"type": "system", "subtype": "init", "cwd": os.getcwd(), "session_id": scenario.get("session_id", "S1"), "model": "fake"})


def read_msg():
    line = sys.stdin.readline()
    if not line:
        record({"eof": True})
        sys.exit(0)
    line = line.strip()
    if not line:
        return read_msg()
    try:
        m = json.loads(line)
    except Exception:
        record({"bad_in": line})
        return read_msg()
    record({"in": m})
    t = m.get("type")
    if t == "control_request":
        sub = m["request"]["subtype"]
        if sub == "interrupt":
            state["interrupted"] = True
        if sub == "initialize" and scenario.get("init_on") == "initialize":
            init()
        out({"type": "control_response", "response": {"subtype": "success", "request_id": m["request_id"], "response": {}}})
    elif t == "user":
        inbox.append(m)
    return m


def play(steps):
    for s in steps:
        if "emit" in s:
            out(subst(s["emit"]))
        elif "raw" in s:
            out(s["raw"])
        elif "stderr" in s:
            sys.stderr.write(s["stderr"] + "\n")
            sys.stderr.flush()
        elif "exit" in s:
            sys.exit(s["exit"])
        elif "sleep" in s:
            time.sleep(s["sleep"])
        elif s.get("until") == "interrupt":
            while not state["interrupted"]:
                read_msg()
        elif s.get("until") == "user":
            while not inbox:
                read_msg()
            record({"steered": inbox.pop(0)})
        elif "ask" in s:
            a = s["ask"]
            out({"type": "control_request", "request_id": a["id"], "request": subst(a["request"])})
            while True:
                m = read_msg()
                if m.get("type") == "control_response" and m["response"].get("request_id") == a["id"]:
                    break
            record({"answer": m["response"]})
            r = m["response"]
            if r.get("subtype") == "error":
                play(a.get("error", []))
            elif r.get("response", {}).get("behavior") == "allow":
                play(a.get("allow", []))
            else:
                play(a.get("deny", []))
        elif "cancel" in s:
            out({"type": "control_cancel_request", "request_id": s["cancel"]})


record({"start": {"argv": args, "cwd": os.getcwd(), "pid": os.getpid(), "mcp_config": mcp_config}})
if scenario.get("init_on", "first_user") == "start":
    init()
turn = 0
turns = scenario.get("turns", [[]])
while True:
    while not inbox:
        read_msg()
    m = inbox.pop(0)
    state["uuid"] = m.get("uuid", "")
    state["interrupted"] = False
    if scenario.get("init_on", "first_user") == "first_user":
        init()
    play(turns[min(turn, len(turns) - 1)] if turns else [])
    turn += 1
