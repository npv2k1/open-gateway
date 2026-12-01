"""Run with the sandbox worker's Python environment."""
import json
import sqlite3
import tempfile
import sys
import unittest
from pathlib import Path
from unittest.mock import Mock

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "src/sandbox"))
from e2b import SandboxNotFoundException, SandboxUnreachableException
from worker import Fault, attach_settings, dispatch, process


class AccountTests(unittest.TestCase):
    def setUp(self):
        self.db = sqlite3.connect(":memory:")
        self.addCleanup(self.db.close)
        self.provider = Mock()
        self.keys = ["first", "second"]
        self.create = dict(op="create", provider="e2b", request_id="request")

    def call(self, **request):
        return process(self.db, request, {"e2b": self.provider}, {"e2b": self.keys})

    def test_quota_and_affinity(self):
        self.provider.create.side_effect = [Fault(429, "quota_exhausted"), "remote"]
        result = self.call(**self.create)
        self.keys.reverse()
        self.provider.operate.return_value = {"state": "running"}
        for operation in ["status", "run", "close"]:
            self.call(op=operation, id=result["id"])
            self.provider.operate.assert_called_with(operation, "second", "remote", None)
        self.assertEqual(self.provider.create.call_count, 2)

    def test_exhausted_and_recovered(self):
        self.provider.create.side_effect = Fault(429, "quota_exhausted")
        with self.assertRaises(Fault) as caught:
            self.call(**self.create)
        self.assertEqual(caught.exception.status, 429)
        self.provider.create.side_effect = None
        self.provider.create.return_value = "new"
        self.assertEqual(self.call(**self.create)["state"], "running")

    def test_uncertain_create_never_uses_next_account_or_replays(self):
        self.provider.create.side_effect = TimeoutError()
        with self.assertRaises(TimeoutError):
            self.call(**self.create)
        with self.assertRaises(Fault) as caught:
            self.call(**self.create)
        self.assertEqual(caught.exception.code, "create_outcome_unknown")
        self.provider.create.assert_called_once_with("first", "request", False)

    def test_inventory_pages_include_old_sessions_and_hide_account_bindings(self):
        self.provider.create.return_value = "remote"
        first = self.call(**self.create)
        for index in range(50):
            self.call(op="create", provider="e2b", request_id=str(index))
        page = self.call(op="list")
        self.assertEqual(len(page["sessions"]), 50)
        last = self.call(op="list", before=page["next_before"])
        self.assertEqual(last["sessions"], [{**first, "provider": "e2b"}])
        self.assertIsNone(last["next_before"])
        self.assertEqual(page["providers"][0], {"name": "e2b", "available": True, "key_count": 2})

    def test_empty_pool_and_unknown_id(self):
        self.keys.clear()
        with self.assertRaises(Fault) as caught:
            self.call(**self.create)
        self.assertEqual(caught.exception.code, "no_keys")
        with self.assertRaises(Fault) as caught:
            self.call(op="status", id="missing")
        self.assertEqual(caught.exception.code, "unknown_id")

    def test_expired_terminal_marks_binding_closed(self):
        self.provider.create.return_value = "remote"
        result = self.call(**self.create)
        self.provider.operate.side_effect = SandboxNotFoundException("sandbox not found")
        for op in ("terminal", "run", "upload"):
            with self.assertRaises(Fault) as caught:
                self.call(op=op, id=result["id"])
            self.assertEqual((caught.exception.status, caught.exception.code), (410, "sandbox_closed"))
        self.assertEqual(self.call(op="status", id=result["id"]), {"state": "closed"})
        self.assertEqual(self.call(op="close", id=result["id"]), {"state": "closed"})
        self.assertEqual(self.call(op="list")["sessions"][0]["state"], "closed")
        self.provider.operate.assert_called_once()

    def test_temporary_connection_error_preserves_binding(self):
        self.provider.create.return_value = "remote"
        result = self.call(**self.create)
        self.provider.operate.side_effect = SandboxUnreachableException("temporary")
        with self.assertRaises(SandboxUnreachableException):
            self.call(op="terminal", id=result["id"])
        self.assertEqual(self.call(op="list")["sessions"][0]["state"], "running")

    def test_missing_key_does_not_change_account(self):
        self.provider.create.return_value = "remote"
        result = self.call(**self.create)
        self.keys.remove("first")
        with self.assertRaises(Fault) as caught:
            self.call(op="run", id=result["id"])
        self.assertEqual(caught.exception.code, "bound_key_missing")
        self.provider.operate.assert_not_called()


class ProviderSettingsTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        self.adapter = Mock()
        self.adapter.create.return_value = "remote-id"
        self.adapter.operate.return_value = {"state": "closed"}
        self.env = {"e2b": ["environment-credential"]}
        self.secret = "admin-added-credential"

    def request(self, op, **args):
        db = sqlite3.connect(self.root / "inventory")
        try:
            attach_settings(db, str(self.root / "credentials"))
            return dispatch(db, {"op": op, **args}, {"e2b": self.adapter}, self.env)
        finally:
            db.close()

    def test_saved_key_is_write_only_and_survives_reopen(self):
        self.request("add_key", provider="e2b", key=self.secret)
        settings = self.request("providers")
        self.assertNotIn(self.secret, json.dumps(settings))
        self.assertNotIn(self.env["e2b"][0], json.dumps(settings))
        self.assertEqual((self.root / "credentials").stat().st_mode & 0o777, 0o600)
        keys = settings["providers"][0]["keys"]
        self.assertEqual([k["source"] for k in keys], ["environment", "admin"])
        self.request("set_key", provider="e2b", key_id=keys[0]["id"], enabled=False)
        created = self.request("create", provider="e2b", request_id="create-one")
        self.adapter.create.assert_called_once_with(self.secret, "create-one", False)
        self.request("set_provider", provider="e2b", enabled=False)
        self.request("set_key", provider="e2b", key_id=keys[1]["id"], enabled=False)
        self.assertEqual(self.request("create", provider="e2b", request_id="create-one"), created)
        self.assertFalse(self.request("list")["providers"][0]["available"])
        with self.assertRaises(Fault) as caught:
            self.request("create", provider="e2b", request_id="create-two")
        self.assertEqual(caught.exception.code, "provider_disabled")
        self.request("close", id=created["id"])
        self.adapter.operate.assert_called_once_with("close", self.secret, "remote-id", None)

    def test_network_default_override_and_replay(self):
        self.request("set_network_default", provider="e2b", allow_internet_access=True)
        self.assertTrue(self.request("providers")["providers"][0]["allow_internet_access"])
        first = self.request("create", provider="e2b", request_id="default")
        self.adapter.create.assert_called_once_with(self.env["e2b"][0], "default", True)
        self.request("create", provider="e2b", request_id="blocked", allow_internet_access=False)
        self.adapter.create.assert_called_with(self.env["e2b"][0], "blocked", False)
        self.assertEqual(first, self.request("create", provider="e2b", request_id="default"))
        self.assertEqual(self.adapter.create.call_count, 2)

    def test_duplicates_validation_and_unsupported_provider(self):
        self.request("add_key", provider="e2b", key=self.secret)
        for secret in [self.secret, self.env["e2b"][0], "   "]:
            with self.assertRaises(Fault):
                self.request("add_key", provider="e2b", key=secret)
        self.request("add_key", provider="sbx", key="staged-key")
        self.assertFalse(self.request("providers")["providers"][1]["supported"])
        with self.assertRaises(Fault) as caught:
            self.request("create", provider="sbx", request_id="sbx-create")
        self.assertEqual(caught.exception.code, "provider_unavailable")


if __name__ == "__main__":
    unittest.main()
