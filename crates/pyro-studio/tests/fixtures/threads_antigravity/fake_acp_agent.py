#!/usr/bin/env python3
"""A scripted fake ACP agent for tests/threads_antigravity.rs. It is not agy and never touches a
network or a model. It speaks newline-delimited JSON-RPC 2.0 on stdio, the shapes of the
Agent Client Protocol (https://agentclientprotocol.com, protocol/*):

  initialize                protocol/initialization   (protocolVersion, agentCapabilities, authMethods)
  authenticate              protocol/initialization   ({methodId})
  session/new               protocol/session-setup    ({cwd, mcpServers}) -> {sessionId, modes, ...}
  session/resume | load     protocol/session-setup    ({sessionId, cwd, mcpServers})
  session/prompt            protocol/prompt-turn      ({sessionId, prompt:[ContentBlock]}) -> {stopReason}
  session/cancel            protocol/prompt-turn      (notification)
  session/update            protocol/prompt-turn      agent_message_chunk, agent_thought_chunk, plan,
                            protocol/tool-calls       tool_call, tool_call_update
  session/request_permission  protocol/tool-calls     ({toolCall, options:[{optionId,name,kind}]})
  session/set_mode          protocol/session-modes
  session/set_model, session/set_config_option   (T3 Code: packages/provider-acp AcpSessionRuntime.ts)

Input, from the environment:
  FAKE_ACP_SCENARIO  JSON, see SCENARIO below
  FAKE_ACP_LOG       a file; every line received is appended as {"recv": message}

SCENARIO keys (all optional):
  agentCapabilities   replaces the default {loadSession:true, sessionCapabilities:{resume:{}}}
  authMethods         replaces [{id:"oauth-personal"}]
  session             extra fields of the session/new result (modes, models, configOptions)
  resume_fails        session/resume and session/load answer an error
  new_auth_required   the first session/new answers -32000 until authenticate has been called
  login_banner        authenticate prints agy's "Open the following link ..." line and hangs
  die_on_init         exit 7 on initialize, after a line on stderr
  hang_on_init        never answers initialize
  load_replay         updates sent (before the answer) by session/load
  prompts             one list of ops per session/prompt, in order; later prompts use "default_prompt"
  default_prompt      ops for prompts after the last scripted one (default: [])

OPS (a prompt's script; at its end the prompt is answered end_turn unless an op answered it):
  {"text": "..."}  {"thought": "..."}   message / thought chunks
  {"update": {...}}                      any session/update payload
  {"request": {"method":..,"params":..}, "then": {"selected:<optionId>": [ops], "cancelled": [ops], "error": [ops], "default": [ops]}}
                                         a request to the client; waits for its reply
  {"wait_cancel": true}                  wait for session/cancel, answer the prompt cancelled
  {"wait_steer": true}                   wait for a second session/prompt; answer the first end_turn
                                         and go on under the second (agy >= 1.5.0, T3 adapter.ts "steersWithPrompt")
  {"stop": "max_tokens", "usage": {..}}  answer the prompt now
  {"error": {"code": n, "message": ".."}}  answer the prompt with an error
  {"garbage": "text"}                    a raw non-JSON line on stdout
  {"exit": n}                            exit now
  {"sleep": seconds}
"""
import json
import os
import queue
import sys
import threading
import time

scn = json.loads(os.environ.get("FAKE_ACP_SCENARIO") or "{}")
log_path = os.environ.get("FAKE_ACP_LOG")
inbox = queue.Queue()


def log(obj):
    if log_path:
        with open(log_path, "a") as f:
            f.write(json.dumps(obj) + "\n")


def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()


def reader():
    for line in sys.stdin:
        line = line.strip()
        if line:
            inbox.put(json.loads(line))
    inbox.put(None)


log({"started": {"argv": sys.argv[1:], "pid": os.getpid(), "cwd": os.getcwd(), "browser": os.environ.get("BROWSER")}})
threading.Thread(target=reader, daemon=True).start()

state = {"sid": None, "authed": False, "prompts": 0, "cancel": False, "extra": [], "running": False, "next_id": 1000}
replies = {}


def update(payload):
    send({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": state["sid"], "update": payload}})


def reply(msg, result):
    send({"jsonrpc": "2.0", "id": msg["id"], "result": result})


def fail(msg, code, text):
    send({"jsonrpc": "2.0", "id": msg["id"], "error": {"code": code, "message": text}})


def pump(pred, timeout=10.0):
    end = time.time() + timeout
    while not pred():
        left = end - time.time()
        if left <= 0:
            log({"fake_timeout": True})
            os._exit(9)
        try:
            msg = inbox.get(timeout=left)
        except queue.Empty:
            continue
        if msg is None:
            os._exit(0)
        handle(msg)


def run_ops(ops, cur):
    """Runs ops for the prompt whose request id is cur[0]. Returns True once the prompt is answered."""
    for op in ops:
        if "text" in op:
            update({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": op["text"]}})
        elif "thought" in op:
            update({"sessionUpdate": "agent_thought_chunk", "content": {"type": "text", "text": op["thought"]}})
        elif "update" in op:
            update(op["update"])
        elif "request" in op:
            state["next_id"] += 1
            rid = state["next_id"]
            params = dict(op["request"].get("params", {}))
            params.setdefault("sessionId", state["sid"])
            send({"jsonrpc": "2.0", "id": rid, "method": op["request"]["method"], "params": params})
            pump(lambda: rid in replies)
            r = replies.pop(rid)
            if "error" in r:
                key = "error"
            else:
                outcome = r.get("result", {}).get("outcome", {})
                key = "selected:" + outcome["optionId"] if outcome.get("outcome") == "selected" else outcome.get("outcome", "error")
            then = op.get("then", {})
            branch = then.get(key, then.get("default", []))
            if run_ops(branch, cur):
                return True
        elif "wait_cancel" in op:
            pump(lambda: state["cancel"])
            state["cancel"] = False
            reply({"id": cur[0]}, {"stopReason": "cancelled"})
            return True
        elif "wait_steer" in op:
            pump(lambda: len(state["extra"]) > 0)
            steer = state["extra"].pop(0)
            reply({"id": cur[0]}, {"stopReason": "end_turn"})
            cur[0] = steer["id"]
        elif "stop" in op:
            result = {"stopReason": op["stop"]}
            if "usage" in op:
                result["usage"] = op["usage"]
            reply({"id": cur[0]}, result)
            return True
        elif "error" in op:
            fail({"id": cur[0]}, op["error"]["code"], op["error"]["message"])
            return True
        elif "garbage" in op:
            sys.stdout.write(op["garbage"] + "\n")
            sys.stdout.flush()
        elif "exit" in op:
            os._exit(op["exit"])
        elif "sleep" in op:
            time.sleep(op["sleep"])
    return False


def run_prompt(msg):
    state["running"] = True
    idx = state["prompts"]
    state["prompts"] += 1
    scripts = scn.get("prompts", [])
    ops = scripts[idx] if idx < len(scripts) else scn.get("default_prompt", [])
    cur = [msg["id"]]
    if not run_ops(ops, cur):
        reply({"id": cur[0]}, {"stopReason": "end_turn"})
    state["running"] = False


def handle(msg):
    log({"recv": msg})
    method = msg.get("method")
    if method is None:
        if "id" in msg:
            replies[msg["id"]] = msg
        return
    params = msg.get("params", {})
    if "id" not in msg:
        if method == "session/cancel":
            state["cancel"] = True
        return
    if method == "initialize":
        if scn.get("hang_on_init"):
            return
        if scn.get("die_on_init"):
            sys.stderr.write("fake agent: cannot start\n")
            sys.stderr.flush()
            os._exit(7)
        reply(msg, {
            "protocolVersion": 1,
            "agentInfo": {"name": "Antigravity ACP Server", "version": "1.5.25"},
            "agentCapabilities": scn.get("agentCapabilities", {"loadSession": True, "sessionCapabilities": {"resume": {}}}),
            "authMethods": scn.get("authMethods", [{"id": "oauth-personal", "name": "Google account"}]),
        })
    elif method == "authenticate":
        if scn.get("login_banner"):
            sys.stdout.write("Open the following link to authenticate the ACP server: https://accounts.google.com/o/oauth2/v2/auth?x=1\n")
            sys.stdout.flush()
            return
        state["authed"] = True
        reply(msg, {})
    elif method == "session/new":
        if scn.get("new_auth_required") and not state["authed"]:
            fail(msg, -32000, "Authentication required")
            return
        state["sid"] = "sess-new-1"
        reply(msg, dict({"sessionId": "sess-new-1"}, **scn.get("session", {})))
    elif method in ("session/resume", "session/load"):
        if scn.get("resume_fails"):
            fail(msg, -32602, "Session not found")
            return
        state["sid"] = params["sessionId"]
        if method == "session/load":
            for u in scn.get("load_replay", []):
                update(u)
        reply(msg, dict(scn.get("session", {})))
    elif method in ("session/set_mode", "session/set_model", "session/set_config_option"):
        reply(msg, {})
    elif method == "session/prompt":
        if state["running"]:
            state["extra"].append(msg)
        else:
            run_prompt(msg)
    else:
        fail(msg, -32601, "Method not found: " + method)


while True:
    m = inbox.get()
    if m is None:
        break
    handle(m)
