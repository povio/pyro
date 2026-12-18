#!/usr/bin/env python3
"""A stand-in for `codex app-server`, for tests. It speaks the app-server JSON-RPC over stdio
(one JSON object per line, no "jsonrpc" field) and plays a scripted transcript. It never
touches the network and knows nothing of models.

Environment:
  FAKE_CODEX_LOG     path: every line it gets and sends is appended as {"dir": "recv"|"send", "msg": ...};
                     the first line is {"argv": [...], "pid": N, "cwd": "..."}.
  FAKE_CODEX_SCRIPT  path: a JSON scenario (see below).

Scenario:
  {"thread_id": "id"?,               # the id thread/start hands out (default thr-fake-1)
   "steer_error": "text"?,           # turn/steer answers with this error
   "resume_error": "text"?,          # thread/resume answers with this error
   "start_error": "text"?,           # initialize answers with this error
   "turns": [[action, ...], ...],    # one list per turn/start; the last one repeats
   "on_interrupt": [action, ...]}    # run after a turn/interrupt arrives (see wait_interrupt)

Actions (strings "$THREAD" and "$TURN" are replaced by the thread and turn id):
  {"send": <message>}                  one line to the client
  {"raw": "text"}                      one line verbatim (garbage)
  {"stderr": "text"}                   a line on stderr
  {"await": <id>}                      wait until the client answered the server request with this id
  {"wait_interrupt": true}             wait for turn/interrupt, run on_interrupt, end the turn
  {"wait_steer": true}                 wait for turn/steer
  {"sleep": seconds}
  {"spawn_sleeper": true}              start `sleep 300` in the same process group and log its pid
  {"exit": code}                       leave at once, no clean-up
"""
import json
import os
import subprocess
import sys
import time

LOG = os.environ.get("FAKE_CODEX_LOG")
SCRIPT = json.load(open(os.environ["FAKE_CODEX_SCRIPT"])) if os.environ.get("FAKE_CODEX_SCRIPT") else {}
THREAD = SCRIPT.get("thread_id", "thr-fake-1")


def log(direction, msg):
    if LOG:
        with open(LOG, "a") as f:
            f.write(json.dumps({"dir": direction, "msg": msg}) + "\n")


def send(msg):
    log("send", msg)
    sys.stdout.write(json.dumps(msg) + "\n")
    sys.stdout.flush()


def result(rid, res):
    send({"id": rid, "result": res})


def error(rid, text):
    send({"id": rid, "error": {"code": -32000, "message": text}})


def thread_obj(cwd):
    return {
        "cliVersion": "0.170.0", "createdAt": 1, "cwd": cwd, "ephemeral": False, "id": THREAD,
        "modelProvider": "openai", "preview": "", "projectId": None, "sessionId": THREAD,
        "source": "appServer", "status": {"type": "idle"}, "turns": [], "updatedAt": 1,
    }


def thread_response(params):
    cwd = params.get("cwd") or os.getcwd()
    return {
        "approvalPolicy": params.get("approvalPolicy") or "on-request", "approvalsReviewer": "user",
        "cwd": cwd, "model": params.get("model") or "fake-model", "modelProvider": "openai",
        "sandbox": {"type": "workspaceWrite"}, "thread": thread_obj(cwd),
    }


def subst(v, turn):
    if isinstance(v, str):
        return v.replace("$THREAD", THREAD).replace("$TURN", turn)
    if isinstance(v, list):
        return [subst(x, turn) for x in v]
    if isinstance(v, dict):
        return {k: subst(x, turn) for k, x in v.items()}
    return v


class Fake:
    def __init__(self):
        self.turn_count = 0
        self.answers = {}
        self.interrupted = False
        self.steered = False
        self.queued = []
        self.cwd = os.getcwd()

    def read(self):
        while True:
            line = sys.stdin.readline()
            if not line:
                sys.exit(0)
            if not line.strip():
                continue
            msg = json.loads(line)
            log("recv", msg)
            return msg

    def dispatch(self, msg, turn=None):
        method, rid = msg.get("method"), msg.get("id")
        if method is None and rid is not None:
            self.answers[json.dumps(rid)] = msg
        elif method == "initialize":
            if SCRIPT.get("start_error"):
                error(rid, SCRIPT["start_error"])
            else:
                result(rid, {"userAgent": "fake-codex/0.170.0", "codexHome": "/tmp/fake-codex-home", "platformFamily": "unix", "platformOs": "macos"})
        elif method == "initialized":
            pass
        elif method == "thread/start":
            result(rid, thread_response(msg["params"]))
            send({"method": "thread/started", "params": {"thread": thread_obj(msg["params"].get("cwd") or self.cwd)}})
        elif method == "thread/resume":
            if SCRIPT.get("resume_error"):
                error(rid, SCRIPT["resume_error"])
            else:
                global THREAD
                THREAD = msg["params"]["threadId"]
                result(rid, thread_response(msg["params"]))
        elif method == "turn/start":
            if turn is not None:
                self.queued.append(msg)
            else:
                self.run_turn(msg)
        elif method == "turn/interrupt":
            self.interrupted = True
            result(rid, {})
        elif method == "turn/steer":
            self.steered = True
            if SCRIPT.get("steer_error"):
                error(rid, SCRIPT["steer_error"])
            else:
                result(rid, {"turnId": msg["params"]["expectedTurnId"]})
        else:
            error(rid, "unknown method " + str(method))

    def run_turn(self, msg):
        self.turn_count += 1
        turn = "turn-%d" % self.turn_count
        self.interrupted = False
        self.steered = False
        result(msg["id"], {"turn": {"id": turn, "items": [], "status": "inProgress"}})
        send({"method": "turn/started", "params": {"threadId": THREAD, "turn": {"id": turn, "items": [], "status": "inProgress"}}})
        turns = SCRIPT.get("turns") or [[]]
        actions = turns[min(self.turn_count, len(turns)) - 1]
        self.run(actions, turn)

    def pump_until(self, cond, turn):
        while not cond():
            self.dispatch(self.read(), turn)

    def run(self, actions, turn):
        for a in actions:
            a = subst(a, turn)
            if "send" in a:
                send(a["send"])
            elif "raw" in a:
                log("send", {"raw": a["raw"]})
                sys.stdout.write(a["raw"] + "\n")
                sys.stdout.flush()
            elif "stderr" in a:
                sys.stderr.write(a["stderr"] + "\n")
                sys.stderr.flush()
            elif "await" in a:
                key = json.dumps(a["await"])
                self.pump_until(lambda: key in self.answers, turn)
            elif a.get("wait_interrupt"):
                self.pump_until(lambda: self.interrupted, turn)
                self.run(SCRIPT.get("on_interrupt", []), turn)
                return  # an interrupted turn does nothing more
            elif a.get("wait_steer"):
                self.pump_until(lambda: self.steered, turn)
            elif "sleep" in a:
                time.sleep(a["sleep"])
            elif a.get("spawn_sleeper"):
                p = subprocess.Popen(["sleep", "300"])
                log("send", {"sleeper_pid": p.pid})
            elif "exit" in a:
                os._exit(a["exit"])

    def main(self):
        log("argv", {"argv": sys.argv[1:], "pid": os.getpid(), "cwd": os.getcwd()})
        while True:
            if self.queued:
                self.run_turn(self.queued.pop(0))
                continue
            self.dispatch(self.read())


if __name__ == "__main__":
    Fake().main()
