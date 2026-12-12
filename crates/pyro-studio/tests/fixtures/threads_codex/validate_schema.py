#!/usr/bin/env python3
"""Checks the messages a fake-server log holds against the JSON Schema Codex generates.

    codex app-server generate-json-schema --out /tmp/codex-schema
    python3 -I validate_schema.py /tmp/codex-schema log.jsonl [log.jsonl ...]

Every message in both directions is checked: client requests against ClientRequest, server
notifications against ServerNotification, server requests against ServerRequest, results
against the per-method response schemas, and our answers to server requests against the
approval response schemas. Exit status 1 and one line per problem when something does not fit.
A small validator (no packages): type, enum, const, required, properties, items, $ref,
oneOf/anyOf/allOf, additionalProperties false.
"""
import json
import os
import sys

schema_dir = sys.argv[1]


def load(name):
    return json.load(open(os.path.join(schema_dir, name)))


ROOTS = {}


def root(name):
    if name not in ROOTS:
        ROOTS[name] = load(name)
    return ROOTS[name]


def resolve(ref, doc):
    node = doc
    for part in ref.lstrip("#/").split("/"):
        node = node[part]
    return node


def check(v, s, doc, path, errs):
    """Appends a problem to errs; returns True when v fits s."""
    if s is True or s == {}:
        return True
    if s is False:
        errs.append(path + ": not allowed")
        return False
    if "$ref" in s:
        return check(v, resolve(s["$ref"], doc), doc, path, errs)
    ok = True
    if "allOf" in s:
        for sub in s["allOf"]:
            ok &= check(v, sub, doc, path, errs)
    for key in ("oneOf", "anyOf"):
        if key in s:
            best = None
            for sub in s[key]:
                e = []
                if check(v, sub, doc, path, e):
                    best = None
                    break
                if best is None or len(e) < len(best):
                    best = e
            else:
                errs.extend(best or [path + ": no alternative fits"])
                ok = False
    if "const" in s and v != s["const"]:
        errs.append("%s: expected %r" % (path, s["const"]))
        return False
    if "enum" in s and v not in s["enum"]:
        errs.append("%s: %r not one of %s" % (path, v, s["enum"]))
        return False
    t = s.get("type")
    if t is not None:
        types = t if isinstance(t, list) else [t]
        def is_type(x):
            return {"string": isinstance(v, str), "integer": isinstance(v, int) and not isinstance(v, bool),
                    "number": isinstance(v, (int, float)) and not isinstance(v, bool), "boolean": isinstance(v, bool),
                    "null": v is None, "array": isinstance(v, list), "object": isinstance(v, dict)}[x]
        if not any(is_type(x) for x in types):
            errs.append("%s: %r is not %s" % (path, v, types))
            return False
    if isinstance(v, dict):
        for r in s.get("required", []):
            if r not in v:
                errs.append("%s: missing %s" % (path, r))
                ok = False
        props = s.get("properties", {})
        for k, x in v.items():
            if k in props:
                ok &= check(x, props[k], doc, path + "." + k, errs)
            elif s.get("additionalProperties") is False:
                errs.append("%s: unexpected %s" % (path, k))
                ok = False
            elif isinstance(s.get("additionalProperties"), dict):
                ok &= check(x, s["additionalProperties"], doc, path + "." + k, errs)
    if isinstance(v, list) and "items" in s:
        for i, x in enumerate(v):
            ok &= check(x, s["items"], doc, "%s[%d]" % (path, i), errs)
    return ok


def variant(file, method):
    for var in root(file)["oneOf"]:
        if var["properties"]["method"]["enum"] == [method]:
            return var
    return None


RESULT_FILES = {
    "initialize": "v1/InitializeResponse.json",
    "thread/start": "v2/ThreadStartResponse.json",
    "thread/resume": "v2/ThreadResumeResponse.json",
    "turn/start": "v2/TurnStartResponse.json",
    "turn/steer": "v2/TurnSteerResponse.json",
    "turn/interrupt": "v2/TurnInterruptResponse.json",
}
ANSWER_FILES = {
    "item/commandExecution/requestApproval": "CommandExecutionRequestApprovalResponse.json",
    "item/fileChange/requestApproval": "FileChangeRequestApprovalResponse.json",
    "item/permissions/requestApproval": "PermissionsRequestApprovalResponse.json",
    "item/tool/requestUserInput": "ToolRequestUserInputResponse.json",
}

problems = 0
checked = 0
for path in sys.argv[2:]:
    client_requests = {}  # id -> method, for results we (the fake) sent
    server_requests = {}  # id -> method, for answers the client sent
    for n, line in enumerate(open(path), 1):
        entry = json.loads(line)
        if "argv" in entry:
            continue
        direction, msg = entry["dir"], entry["msg"]
        where = "%s:%d" % (os.path.basename(path), n)
        errs = []
        if "raw" in msg or "sleeper_pid" in msg:
            continue
        key = json.dumps(msg.get("id"))
        if "method" in msg and "id" in msg:
            if direction == "recv":  # the client asked
                client_requests[key] = msg["method"]
                var = variant("ClientRequest.json", msg["method"])
                target = (var, root("ClientRequest.json"))
            else:  # the fake (server) asked
                server_requests[key] = msg["method"]
                var = variant("ServerRequest.json", msg["method"])
                target = (var, root("ServerRequest.json"))
            if var is None:
                errs.append("method %s is not in the schema" % msg["method"])
            else:
                check(msg, target[0], target[1], "msg", errs)
        elif "method" in msg:
            if direction == "recv":
                if msg["method"] != "initialized":
                    errs.append("unexpected client notification %s" % msg["method"])
            else:
                var = variant("ServerNotification.json", msg["method"])
                if var is None:
                    errs.append("notification %s is not in the schema" % msg["method"])
                else:
                    check(msg, var, root("ServerNotification.json"), "msg", errs)
        elif "id" in msg:
            if "error" in msg:
                check(msg, root("JSONRPCError.json"), root("JSONRPCError.json"), "msg", errs)
            elif direction == "send":  # a result for a client request
                method = client_requests.get(key)
                f = RESULT_FILES.get(method)
                if f:
                    check(msg["result"], root(f), root(f), "result", errs)
                else:
                    errs.append("no result schema for %s" % method)
            else:  # the client answered a server request
                method = server_requests.get(key)
                f = ANSWER_FILES.get(method)
                if f:
                    check(msg["result"], root(f), root(f), "result", errs)
                else:
                    errs.append("no answer schema for %s" % method)
        checked += 1
        for e in errs:
            problems += 1
            print("%s: %s" % (where, e))
print("%d messages checked, %d problems" % (checked, problems))
sys.exit(1 if problems else 0)
