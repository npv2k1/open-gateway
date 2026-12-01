"""Server-side adapter. Only the gateway starts this worker, with JSON on stdin."""
import base64
import hashlib
import json
import os
import stat
import sqlite3
import sys
import uuid
import threading

from httpx import TimeoutException as HttpTimeout
from e2b import CommandExitException, FileNotFoundException, PtySize, Sandbox, SandboxNotFoundException, SandboxException, TimeoutException


class Fault(Exception):
    def __init__(self, status, code):
        self.status = status
        self.code = code


def key_id(key):
    return hashlib.sha256(key.encode()).hexdigest()


def attach_settings(db, path):
    # SQLite inherits this mode for its journal. Keep credentials outside the inventory DB.
    fd = os.open(path, os.O_CREAT | os.O_RDWR | os.O_NOFOLLOW, 0o600)
    try:
        info = os.fstat(fd)
        if not stat.S_ISREG(info.st_mode) or info.st_uid != os.geteuid():
            raise Fault(503, "invalid_settings_file")
        if stat.S_IMODE(info.st_mode) != 0o600:
            os.fchmod(fd, 0o600)
    finally:
        os.close(fd)
    db.execute("ATTACH DATABASE ? AS settings", (path,))
    db.execute("""CREATE TABLE IF NOT EXISTS settings.providers (
        provider TEXT PRIMARY KEY, enabled INTEGER NOT NULL)""")
    db.execute("""CREATE TABLE IF NOT EXISTS settings.network_defaults (
        provider TEXT PRIMARY KEY, allow_internet_access INTEGER NOT NULL)""")
    db.execute("""CREATE TABLE IF NOT EXISTS settings.credentials (
        provider TEXT NOT NULL, id TEXT NOT NULL, secret TEXT, enabled INTEGER NOT NULL,
        PRIMARY KEY(provider,id))""")


def dispatch(db, req, adapters, environment):
    names = ("e2b", "sbx")
    op = req["op"]
    name = req.get("provider")
    if name is not None and name not in names:
        raise Fault(400, "unknown_provider")

    if op == "set_network_default":
        if name != "e2b":
            raise Fault(400, "unsupported_network_provider")
        with db:
            db.execute("INSERT INTO settings.network_defaults VALUES (?,?) ON CONFLICT(provider) "
                       "DO UPDATE SET allow_internet_access=excluded.allow_internet_access",
                       (name, req["allow_internet_access"]))
        return {"saved": True}
    if op == "set_provider":
        with db:
            db.execute("INSERT INTO settings.providers VALUES (?,?) ON CONFLICT(provider) "
                       "DO UPDATE SET enabled=excluded.enabled", (name, req["enabled"]))
        return {"saved": True}
    if op == "add_key":
        secret = req["key"].strip()
        if not secret or len(secret) > 4096 or any(c.isspace() or not c.isprintable() for c in secret):
            raise Fault(400, "invalid_key")
        if secret in environment.get(name, []):
            raise Fault(409, "key_already_configured")
        with db:
            added = db.execute("INSERT OR IGNORE INTO settings.credentials VALUES (?,?,?,1)",
                               (name, key_id(secret), secret)).rowcount
            if not added:
                raise Fault(409, "key_already_configured")
        return {"saved": True}

    stored = {(p, kid): (key, bool(enabled)) for p, kid, key, enabled in db.execute(
        "SELECT provider,id,secret,enabled FROM settings.credentials ORDER BY rowid")}
    switches = dict(db.execute("SELECT provider,enabled FROM settings.providers"))
    network_defaults = dict(db.execute("SELECT provider,allow_internet_access FROM settings.network_defaults"))
    if op == "create" and req.get("allow_internet_access") is None:
        req = {**req, "allow_internet_access": bool(network_defaults.get(name, False))}
    pools, active, summaries = {}, {}, []
    for provider in names:
        env_keys = environment.get(provider, [])
        managed = [key for (p, _), (key, _) in stored.items() if p == provider and key]
        pools[provider] = list(dict.fromkeys([*env_keys, *managed]))
        active[provider] = []
        entries = []
        for key in pools[provider]:
            kid = key_id(key)
            enabled = stored.get((provider, kid), (None, True))[1]
            if enabled and switches.get(provider, True):
                active[provider].append(key)
            entries.append({"id": kid, "source": "environment" if key in env_keys else "admin",
                            "enabled": enabled})
        summaries.append({"name": provider, "enabled": bool(switches.get(provider, True)),
                          "allow_internet_access": bool(network_defaults.get(provider, False)),
                          "supported": provider in adapters, "keys": entries})

    if op == "providers":
        return {"providers": summaries}
    if op == "set_key":
        kid = req["key_id"]
        if not any(key_id(k) == kid for k in pools[name]):
            raise Fault(404, "unknown_key")
        with db:
            db.execute("INSERT INTO settings.credentials VALUES (?,?,NULL,?) "
                       "ON CONFLICT(provider,id) DO UPDATE SET enabled=excluded.enabled",
                       (name, kid, req["enabled"]))
        return {"saved": True}
    return process(db, req, adapters, pools, active, switches)


def terminal(sandbox, request):
    def emit(frame):
        print(json.dumps(frame), flush=True)

    handle = sandbox.pty.create(PtySize(rows=request["rows"], cols=request["cols"]), timeout=180)

    def forward_input():
        try:
            # A separate reader can remain blocked when the guest exits naturally.
            for line in os.fdopen(os.dup(sys.stdin.fileno()), "rb"):
                event = json.loads(line)
                if event["type"] == "input":
                    sandbox.pty.send_stdin(handle.pid, event["data"].encode(), request_timeout=10)
                elif event["type"] == "resize":
                    size = PtySize(rows=event["rows"], cols=event["cols"])
                    sandbox.pty.resize(handle.pid, size, request_timeout=10)
        finally:
            sandbox.pty.kill(handle.pid, request_timeout=5)

    def output(chunk):
        for start in range(0, len(chunk), 16384):
            emit({"data": base64.b64encode(chunk[start:start + 16384]).decode("ascii")})

    # An EOF on the gateway pipe ends the remote shell, even when it is idle.
    threading.Thread(target=forward_input, daemon=True).start()
    emit({"terminal": request["terminal"]})
    try:
        result = handle.wait(on_pty=output)
    except CommandExitException as exc:
        result = exc
    return {"exit_code": result.exit_code}


class E2B:
    def create(self, key, request_id, allow_internet_access):
        try:
            return Sandbox.create(
                api_key=key, timeout=180, request_timeout=15, retries=0, secure=True,
                allow_internet_access=allow_internet_access, idempotency_key=request_id,
            ).sandbox_id
        except SandboxException as exc:
            if exc.status_code in (402, 429):
                raise Fault(429, "quota_exhausted") from None
            raise

    def operate(self, op, key, remote, payload):
        opts = dict(api_key=key, request_timeout=15, retries=0)
        if op == "close":
            Sandbox.kill(remote, **opts)
            return {"state": "closed"}
        if op == "status":
            try:
                return {"state": Sandbox.get_info(remote, **opts).state.value}
            except SandboxException as exc:
                if exc.status_code == 404:
                    return {"state": "closed"}
                raise
        if op in ("get_network", "set_network"):
            info = Sandbox.get_info(remote, **opts)
            rules = info.network or {}
            # The upstream update replaces the entire egress policy, including proxies.
            custom = any(rules.get(k) for k in ("allow_out", "deny_out", "rules", "egress_proxy")) or "dns_servers" in rules
            if op == "set_network":
                if custom:
                    raise Fault(409, "custom_egress_policy")
                Sandbox.update_network(remote, {"allow_internet_access": payload["allow_internet_access"]}, **opts)
                info = Sandbox.get_info(remote, **opts)
            return {"allow_internet_access": info.allow_internet_access, "custom": custom}
        sandbox = Sandbox.connect(remote, timeout=180, **opts)
        if op == "terminal":
            return terminal(sandbox, payload)
        if op == "upload":
            content = base64.b64decode(payload["data"], validate=True)
            sandbox.files.write(payload["path"], content, request_timeout=30)
            return {"bytes": len(content)}
        if op == "download":
            content = bytearray()
            with sandbox.files.read(payload["path"], format="stream", request_timeout=30) as stream:
                for chunk in stream:
                    if len(content) + len(chunk) > 8 * 1024 * 1024:
                        raise Fault(413, "file_too_large")
                    content.extend(chunk)
            return {"data": base64.b64encode(content).decode("ascii")}
        if op != "run":
            raise Fault(400, "unknown_operation")
        try:
            result = sandbox.commands.run(payload, timeout=20)
        except CommandExitException as exc:
            result = exc
        return {"stdout": result.stdout[:65536], "stderr": result.stderr[:65536],
                "exit_code": result.exit_code}


def process(db, req, providers, pools, active=None, switches=None):
    if active is None:
        active = pools
    switches = switches or {}
    db.execute("""CREATE TABLE IF NOT EXISTS sandbox_sessions (
        request_id TEXT PRIMARY KEY, id TEXT UNIQUE NOT NULL, provider TEXT NOT NULL,
        state TEXT NOT NULL, remote TEXT, account TEXT)""")
    op = req["op"]
    if op == "list":
        before = req.get("before")
        rows = db.execute(
            "SELECT rowid,id,provider,state FROM sandbox_sessions "
            "WHERE rowid < ? ORDER BY rowid DESC LIMIT 51",
            (before if before is not None else 2**63 - 1,),
        ).fetchall()
        return {
            "sessions": [{"id": sid, "provider": provider, "state": state}
                         for _, sid, provider, state in rows[:50]],
            "next_before": rows[49][0] if len(rows) > 50 else None,
            "providers": [{"name": name, "key_count": len(active.get(name, [])),
                           "available": name in providers and bool(active.get(name))}
                          for name in ("e2b", "sbx")],
        }
    if op == "create":
        provider = req["provider"]
        if provider not in providers:
            raise Fault(503, "provider_unavailable")
        keys = active.get(provider, [])
        request_id = req["request_id"]
        sandbox_id = str(uuid.uuid4())
        with db:
            inserted = db.execute(
                "INSERT OR IGNORE INTO sandbox_sessions VALUES (?,?,?,'pending',NULL,NULL)",
                (request_id, sandbox_id, provider)).rowcount
            if inserted and not switches.get(provider, True):
                raise Fault(503, "provider_disabled")
            if inserted and not keys:
                raise Fault(503, "no_keys")
        if not inserted:
            old_id, old_provider, state = db.execute(
                "SELECT id,provider,state FROM sandbox_sessions WHERE request_id=?", (request_id,)
            ).fetchone()
            if old_provider != provider:
                raise Fault(409, "provider_conflict")
            if state == "pending":
                raise Fault(409, "create_outcome_unknown")
            return {"id": old_id, "state": state}
        for key in keys:
            try:
                remote = providers[provider].create(key, request_id, req.get("allow_internet_access", False))
            except Fault as exc:
                if exc.code == "quota_exhausted":
                    continue
                raise
            with db:
                db.execute("UPDATE sandbox_sessions SET state='running', remote=?, account=? WHERE id=?",
                           (remote, key_id(key), sandbox_id))
            return {"id": sandbox_id, "state": "running"}
        with db:
            db.execute("DELETE FROM sandbox_sessions WHERE id=?", (sandbox_id,))
        raise Fault(429, "quota_exhausted")

    row = db.execute("SELECT provider,state,remote,account FROM sandbox_sessions WHERE id=?",
                     (req["id"],)).fetchone()
    if not row:
        raise Fault(404, "unknown_id")
    provider, state, remote, account = row
    if state == "closed":
        if op in ("close", "status"):
            return {"state": "closed"}
        raise Fault(410, "sandbox_closed")
    if state != "running":
        raise Fault(409, "sandbox_unavailable")
    key = next((k for k in pools.get(provider, []) if key_id(k) == account), None)
    if not key:
        raise Fault(503, "bound_key_missing")
    payload = req if op in ("terminal", "upload", "download", "set_network") else req.get("command")
    try:
        result = providers[provider].operate(op, key, remote, payload)
    except SandboxNotFoundException:
        # The E2B SDK does not attach an HTTP status to this exception.
        result = {"state": "closed"}
    if result.get("state") == "closed":
        with db:
            db.execute("UPDATE sandbox_sessions SET state='closed' WHERE id=?", (req["id"],))
        if op not in ("status", "close"):
            raise Fault(410, "sandbox_closed")
    return result


def main():
    req = json.loads(sys.stdin.readline())
    try:
        environment = {name: [v.strip() for v in os.getenv(
            "OPEN_GATEWAY_" + name.upper() + "_KEYS", "").split(",") if v.strip()]
            for name in ("e2b", "sbx")}
        path = os.environ["OPEN_GATEWAY_SANDBOX_DB"]
        with sqlite3.connect(path) as db:
            attach_settings(db, os.getenv("OPEN_GATEWAY_SANDBOX_KEYS_DB", path + ".keys"))
            result = dispatch(db, req, {"e2b": E2B()}, environment)
        return {"status": 200, "body": result}
    except Fault as exc:
        status, code = exc.status, exc.code
    except FileNotFoundException:
        status, code = 404, "file_not_found"
    except (TimeoutException, TimeoutError, HttpTimeout):
        status, code = 504, "timeout"
    except SandboxException as exc:
        if req.get("op") in ("upload", "download") and (
                exc.status_code == 403 or "permission denied" in str(exc).lower()):
            status, code = 403, "file_permission_denied"
        else:
            status, code = {404: (404, "upstream_not_found"), 504: (504, "timeout")}.get(
                exc.status_code, (502, "provider_error"))
    except Exception:
        status, code = 500, "adapter_error"
    return {"status": status, "body": {"error": code}}


if __name__ == "__main__":
    print(json.dumps(main()))
