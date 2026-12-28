#!/usr/bin/env python3
"""Offline unit tests for contrib/plugins/t3-live against a fake T3 MCP server.

Runnable via BOTH:
  PYTHONDONTWRITEBYTECODE=1 python3 -B -m unittest contrib/plugins/t3-live/test_t3_live.py
  PYTHONDONTWRITEBYTECODE=1 python3 contrib/plugins/t3-live/test_t3_live.py
"""
import json
import os
import select
import subprocess
import sys
import tempfile
import threading
import time
import unittest
from http.server import BaseHTTPRequestHandler, HTTPServer

TOKEN = "test-token"
HERE = os.path.dirname(os.path.abspath(__file__))
BIN_PATH = os.path.join(HERE, "bin", "t3-live")


MAX_REQUEST_BYTES = 1024 * 1024


class FakeMcpServer(HTTPServer):
    def __init__(self, single_thread=False):
        self.calls = []
        self.tool_calls = []
        self.single_thread = single_thread
        super().__init__(("127.0.0.1", 0), FakeMcpHandler)


class FakeMcpHandler(BaseHTTPRequestHandler):
    timeout = 5.0

    def log_message(self, *a):
        pass

    def _tool(self, name, args):
        self.server.tool_calls.append((name, args))
        if name == "t3_project_list":
            return {
                "projects": [
                    {"id": "p1", "title": "naarchy", "workspaceRoot": "/w/naarchy", "deletedAt": None},
                    {"id": "p2", "title": "gone", "workspaceRoot": "/w/gone", "deletedAt": "2026-01-01T00:00:00Z"},
                ],
                "nextCursor": None,
            }
        if name == "t3_thread_list":
            assert args.get("projectId") == "p1", args
            assert "running" in args["statuses"]
            threads = [
                {
                    "threadId": "t1",
                    "title": "Fix pill",
                    "status": "running",
                    "latestRunId": "r1",
                    "updatedAt": "2026-10-10T12:00:00.000Z",
                }
            ]
            if not self.server.single_thread:
                threads.append(
                    {
                        "threadId": "t2",
                        "title": "Ask me",
                        "status": "running",
                        "latestRunId": "r2",
                        "updatedAt": "2026-10-10T12:01:00.000Z",
                    }
                )
            return {
                "projectId": "p1",
                "currentThreadId": None,
                "nextCursor": None,
                "total": len(threads),
                "threads": threads,
            }
        if name == "t3_thread_read":
            tid = args["threadId"]
            return {
                "thread": {
                    "threadId": tid,
                    "activeRunId": "r" + tid[1:],
                    "latestRunId": "r" + tid[1:],
                    "pendingRequestCount": 1 if tid == "t2" else 0,
                    "branch": None,
                },
                "recentRuns": [
                    {
                        "runId": "r" + tid[1:],
                        "status": "running",
                        "requestedAt": "2026-10-10T11:59:00.000Z",
                        "startedAt": "2026-10-10T11:59:30.000Z" if tid == "t1" else None,
                    }
                ],
                "items": [],
                "nextPosition": None,
                "hasMore": False,
            }
        raise AssertionError(name)

    def do_POST(self):
        if self.headers.get("authorization") != "Bearer " + TOKEN:
            self.send_response(401)
            self.end_headers()
            return
        raw_len = self.headers.get("content-length")
        try:
            content_len = int(raw_len) if raw_len is not None else -1
        except ValueError:
            content_len = -1
        if content_len < 0 or content_len > MAX_REQUEST_BYTES:
            self.send_response(400)
            self.end_headers()
            return
        try:
            body = json.loads(self.rfile.read(content_len))
        except (ValueError, UnicodeDecodeError):
            self.send_response(400)
            self.end_headers()
            return
        if not isinstance(body, dict):
            self.send_response(400)
            self.end_headers()
            return
        self.server.calls.append(body.get("method"))
        if "id" not in body:
            self.send_response(202)
            self.end_headers()
            return
        if body["method"] == "initialize":
            result = {
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "serverInfo": {"name": "T3 Code"},
            }
        else:
            assert self.headers.get("mcp-session-id") == "s1"
            p = body["params"]
            data = self._tool(p["name"], p["arguments"])
            result = {
                "content": [{"type": "text", "text": json.dumps(data)}],
                "structuredContent": data,
                "isError": False,
            }
        payload = json.dumps({"jsonrpc": "2.0", "id": body["id"], "result": result})
        self.send_response(200)
        self.send_header("content-type", "text/event-stream")
        self.send_header("mcp-session-id", "s1")
        self.end_headers()
        self.wfile.write(("event: message\ndata: %s\n\n" % payload).encode())


def clean_env(data_dir, port, **overrides):
    env = {
        k: v
        for k, v in os.environ.items()
        if not k.startswith(("T3_", "T3CODE_", "NAARCHY_", "PYTHON"))
        and not k.lower().endswith("_proxy")
        and k.lower() != "no_proxy"
    }
    env.update(
        {
            "T3_URL": "http://127.0.0.1:%d" % port,
            "T3_MCP_TOKEN": TOKEN,
            "T3_LIVE_AUTO_TOKEN": "0",
            "T3CODE_HOME": data_dir,
            "NAARCHY_PLUGIN_DATA": data_dir,
            "PYTHONDONTWRITEBYTECODE": "1",
        }
    )
    env.update(overrides)
    return env


class LineReader:
    """Unbuffered fd line reader safe with select.select (avoids BufferedReader hidden buffer)."""

    def __init__(self, stream):
        self.fd = stream.fileno()
        self.buf = bytearray()

    def read_json(self, timeout=5.0):
        deadline = time.monotonic() + timeout
        while True:
            nl = self.buf.find(b"\n")
            if nl != -1:
                raw = bytes(self.buf[:nl])
                del self.buf[: nl + 1]
                return json.loads(raw.decode("utf-8"))
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise TimeoutError("timed out waiting for plugin stdout line")
            ready, _, _ = select.select([self.fd], [], [], remaining)
            if not ready:
                raise TimeoutError("timed out waiting for plugin stdout line")
            chunk = os.read(self.fd, 4096)
            if not chunk:
                raise EOFError("plugin stdout closed unexpectedly")
            self.buf.extend(chunk)


def close_proc_pipes(proc):
    for stream in (proc.stdin, proc.stdout, proc.stderr):
        if stream is not None and not stream.closed:
            try:
                stream.close()
            except OSError:
                pass


def terminate_proc(proc):
    try:
        if proc.poll() is None:
            proc.terminate()
            try:
                proc.wait(timeout=3)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait(timeout=2)
    finally:
        close_proc_pipes(proc)


class T3LiveTests(unittest.TestCase):
    def _start_server(self, single_thread=False):
        server = FakeMcpServer(single_thread=single_thread)
        thread = threading.Thread(
            target=server.serve_forever, kwargs={"poll_interval": 0.01}, daemon=True
        )
        started = False

        def cleanup():
            try:
                if started:
                    server.shutdown()
            finally:
                server.server_close()
                if started:
                    thread.join(timeout=2)

        self.addCleanup(cleanup)
        self.assertEqual(server.server_address[0], "127.0.0.1")
        thread.start()
        started = True
        return server

    def _spawn_plugin(self, env):
        proc = subprocess.Popen(
            [sys.executable, "-I", "-B", BIN_PATH],
            env=env,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            bufsize=0,
        )
        self.addCleanup(terminate_proc, proc)
        return proc

    def _temp_data_dir(self):
        td = tempfile.TemporaryDirectory()
        self.addCleanup(td.cleanup)
        return td.name

    def test_once_snapshot_api2_actions_and_single_thread_refresh(self):
        server = self._start_server(single_thread=False)
        data = self._temp_data_dir()
        env = clean_env(data, server.server_port, T3_LIVE_ONCE="1")
        out = subprocess.run(
            [sys.executable, "-I", "-B", BIN_PATH],
            env=env,
            capture_output=True,
            text=True,
            timeout=15,
        )
        self.assertEqual(out.returncode, 0, out.stderr)
        acts = {a["id"]: a for a in json.loads(out.stdout)}
        self.assertEqual(acts["t1"]["title"], "naarchy")
        self.assertEqual(acts["t1"]["detail"], "running · Fix pill")
        self.assertEqual(acts["t1"]["started_at"], 1791633570)
        self.assertEqual(acts["t2"]["detail"], "needs you · Ask me")
        self.assertEqual(acts["t2"]["priority"], 70)
        self.assertEqual(acts["t1"]["priority"], 40)
        self.assertEqual(acts["t2"]["started_at"], 1791633540)
        self.assertEqual(acts["t1"]["action"], {"kind": "invoke", "token": "cycle"})
        self.assertEqual(acts["t2"]["action"], {"kind": "invoke", "token": "cycle"})
        self.assertEqual(server.calls[:2], ["initialize", "notifications/initialized"])

        # Single-thread snapshot emits token="refresh" under api=2.
        server_single = self._start_server(single_thread=True)
        env_single = clean_env(data, server_single.server_port, T3_LIVE_ONCE="1")
        out_single = subprocess.run(
            [sys.executable, "-I", "-B", BIN_PATH],
            env=env_single,
            capture_output=True,
            text=True,
            timeout=15,
        )
        self.assertEqual(out_single.returncode, 0, out_single.stderr)
        acts_single = json.loads(out_single.stdout)
        self.assertEqual(len(acts_single), 1)
        self.assertEqual(acts_single[0]["action"], {"kind": "invoke", "token": "refresh"})

        # Explicit NAARCHY_API=1 in once mode omits action.
        env_v1 = clean_env(data, server.server_port, T3_LIVE_ONCE="1", NAARCHY_API="1")
        out_v1 = subprocess.run(
            [sys.executable, "-I", "-B", BIN_PATH],
            env=env_v1,
            capture_output=True,
            text=True,
            timeout=15,
        )
        self.assertEqual(out_v1.returncode, 0, out_v1.stderr)
        for act in json.loads(out_v1.stdout):
            self.assertNotIn("action", act)

    def test_unauthorized_token_rejected(self):
        server = self._start_server()
        data = self._temp_data_dir()
        env = clean_env(data, server.server_port, T3_LIVE_ONCE="1", T3_MCP_TOKEN="wrong")
        bad = subprocess.run(
            [sys.executable, "-I", "-B", BIN_PATH],
            env=env,
            capture_output=True,
            text=True,
            timeout=15,
        )
        self.assertEqual(bad.returncode, 1)
        self.assertIn("rejected", bad.stderr)

    def test_api2_live_hello_cycle_dismiss_refresh_and_clean_eof(self):
        server = self._start_server()
        data = self._temp_data_dir()
        env = clean_env(
            data,
            server.server_port,
            NAARCHY_PLUGIN="t3-live",
            NAARCHY_API="2",
            T3_LIVE_INTERVAL="60",
        )
        proc = self._spawn_plugin(env)
        reader = LineReader(proc.stdout)
        hello = {"type": "hello", "api": 2, "naarchy": "0.5.3", "plugin": "t3-live"}
        proc.stdin.write((json.dumps(hello) + "\n").encode("utf-8"))
        proc.stdin.flush()

        # Receive initial 2 activities in headline order (t2 prio 70, t1 prio 40).
        first = reader.read_json()
        second = reader.read_json()
        initial = {m["id"]: m for m in (first, second)}
        self.assertEqual(set(initial.keys()), {"t1", "t2"})
        self.assertEqual(initial["t2"]["priority"], 70)
        self.assertEqual(initial["t1"]["priority"], 40)
        self.assertEqual(initial["t2"]["action"], {"kind": "invoke", "token": "cycle"})

        # Click 1: cycle from t2 -> boosts t1 to focused priority 85 immediately (no 60s wait!).
        proc.stdin.write(b'{"type":"invoke","id":"t2","token":"cycle","seq":1}\n')
        proc.stdin.flush()
        cycled = reader.read_json(timeout=2.0)
        self.assertEqual(cycled["type"], "activity")
        self.assertEqual(cycled["id"], "t1")
        self.assertEqual(cycled["priority"], 85)

        # Click 2: cycle past last item -> wraps back to automatic priority (t1 back to 40).
        proc.stdin.write(b'{"type":"invoke","id":"t1","token":"cycle","seq":2}\n')
        proc.stdin.flush()
        wrapped = reader.read_json(timeout=2.0)
        self.assertEqual(wrapped["type"], "activity")
        self.assertEqual(wrapped["id"], "t1")
        self.assertEqual(wrapped["priority"], 40)

        # Dismiss t2 locally -> clears t2 immediately and switches remaining t1 action to refresh.
        proc.stdin.write(b'{"type":"invoke","id":"t2","token":"dismiss","seq":3}\n')
        proc.stdin.flush()
        ev1 = reader.read_json(timeout=2.0)
        ev2 = reader.read_json(timeout=2.0)
        by_type = {ev1["type"]: ev1, ev2["type"]: ev2}
        self.assertEqual(by_type["clear"], {"type": "clear", "id": "t2"})
        self.assertEqual(by_type["activity"]["id"], "t1")
        self.assertEqual(by_type["activity"]["action"], {"kind": "invoke", "token": "refresh"})

        # Refresh restores dismissed t2 and triggers a fresh MCP poll without waiting 60s.
        calls_before = len(server.tool_calls)
        proc.stdin.write(b'{"type":"invoke","id":"t1","token":"refresh","seq":4}\n')
        proc.stdin.flush()
        restored = {reader.read_json(timeout=2.0)["id"], reader.read_json(timeout=2.0)["id"]}
        self.assertEqual(restored, {"t1", "t2"})
        # Wait briefly (up to 3.0s) for the coalesced refresh MCP poll to complete.
        deadline = time.monotonic() + 3.0
        while len(server.tool_calls) <= calls_before and time.monotonic() < deadline:
            time.sleep(0.05)
        self.assertGreater(len(server.tool_calls), calls_before)

        # Closing stdin causes clean exit 0.
        proc.stdin.close()
        rc = proc.wait(timeout=5)
        self.assertEqual(rc, 0, proc.stderr.read().decode("utf-8", "replace"))

    def test_api1_hello_backwards_compatibility_omits_actions(self):
        server = self._start_server()
        data = self._temp_data_dir()
        env = clean_env(
            data,
            server.server_port,
            NAARCHY_PLUGIN="t3-live",
            NAARCHY_API="1",
            T3_LIVE_INTERVAL="60",
        )
        proc = self._spawn_plugin(env)
        reader = LineReader(proc.stdout)
        proc.stdin.write(b'{"type":"hello","api":1,"naarchy":"0.5.3","plugin":"t3-live"}\n')
        proc.stdin.flush()
        m1 = reader.read_json()
        m2 = reader.read_json()
        self.assertNotIn("action", m1)
        self.assertNotIn("action", m2)
        proc.stdin.close()
        self.assertEqual(proc.wait(timeout=5), 0)

    def test_malformed_oversized_and_non_utf8_stdin_resilience(self):
        server = self._start_server()
        data = self._temp_data_dir()
        env = clean_env(
            data,
            server.server_port,
            NAARCHY_PLUGIN="t3-live",
            NAARCHY_API="2",
            T3_LIVE_INTERVAL="60",
        )
        proc = self._spawn_plugin(env)
        reader = LineReader(proc.stdout)
        proc.stdin.write(b'{"type":"hello","api":2,"naarchy":"0.5.3","plugin":"t3-live"}\n')
        proc.stdin.flush()
        reader.read_json()
        reader.read_json()

        # Feed junk: invalid JSON, non-object JSON, boolean api, unknown token, invalid UTF-8,
        # and an oversized >16 KiB line smuggling a fake invoke at the tail.
        junk = [
            b"not json at all\n",
            b"123\n",
            b"[]\n",
            b'{"type":"hello","api":true}\n',
            b'{"type":"unknown","foo":"bar"}\n',
            b'{"type":"invoke","id":"t1","token":"evil_cmd","seq":1}\n',
            b'{"type":"invoke","id":"nonexistent","token":"dismiss","seq":2}\n',
            b"\xff\xfe\xfd\n",
            b"A" * (20 * 1024) + b'{"type":"invoke","id":"t2","token":"dismiss","seq":99}\n',
        ]
        for chunk in junk:
            proc.stdin.write(chunk)
        # Follow with a legitimate cycle invoke — must still be alive and respond cleanly!
        proc.stdin.write(b'{"type":"invoke","id":"t2","token":"cycle","seq":10}\n')
        proc.stdin.flush()

        cycled = reader.read_json(timeout=3.0)
        self.assertEqual(cycled["type"], "activity")
        self.assertEqual(cycled["id"], "t1")
        self.assertEqual(cycled["priority"], 85)

        proc.stdin.close()
        self.assertEqual(proc.wait(timeout=5), 0)


if __name__ == "__main__":
    unittest.main()
