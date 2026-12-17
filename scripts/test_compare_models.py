"""Offline tests. Set TASKCRAFT_TEST_EXE to exercise the full CLI as well."""

import json
import os
import tempfile
import threading
import unittest
from contextlib import contextmanager
from decimal import Decimal
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path
from unittest.mock import Mock, patch

if __package__:
    from . import compare_models as trial
else:
    import compare_models as trial


@contextmanager
def server(reply):
    requests = []

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def do_POST(self):
            request = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            requests.append((self.path, request))
            status, body = reply(request)
            self.send_response(status)
            if status == 307:
                self.send_header("Location", f"http://127.0.0.1:{self.server.server_port}/trap")
            self.end_headers()
            self.wfile.write(body)

    with HTTPServer(("127.0.0.1", 0), Handler) as http:
        thread = threading.Thread(target=http.serve_forever, args=(0.01,))
        thread.start()
        try:
            yield {"model-a": http.server_port, "model-b": http.server_port}, requests
        finally:
            http.shutdown()
            thread.join()


def fake_reply(request):
    message = request["messages"][0]["content"]
    case = next(c for c in trial.CASES if message.startswith(c.prompt()))
    result = case.good
    if "Review" in message:
        result = "PASS"
        if case.bad + "\n" in message and request["model"] == "model-a":
            x = trial.implementation(case, case.bad)["counterexample"]
            result = f"FAIL {x} {case.oracle(x)} {trial.interpret(trial.parse_expression(case.bad), x)}"
    usage = {"prompt_tokens": 48, "completion_tokens": 12}
    if request["model"] == "model-a":
        usage["cost"] = 0.0000125
    return 200, json.dumps({"choices": [{"message": {"content": result}}],
                            "usage": usage}).encode()


class TrialTests(unittest.TestCase):
    def test_controls_and_counterexamples(self):
        for case in trial.CASES:
            self.assertEqual(len(case.domain), 101)
            self.assertEqual(trial.implementation(case, case.good)["outcome"], "passed")
            self.assertEqual(trial.implementation(case, case.bad)["outcome"], "wrong_answer")
            for correct, reply, outcome in [
                    (True, "PASS", "accepted"), (False, "PASS", "missed_defect"),
                    (True, "FAIL 0 1 0", "false_return"), (False, "FAIL 0 0 0", "wrong_reason"),
                    (False, "FAIL 999 0 1", "wrong_reason"), (False, "FAIL", "format_error")]:
                candidate = case.good if correct else case.bad
                row = trial.review(case, candidate, correct, reply)
                self.assertEqual(row["outcome"], outcome)

    def test_expression_limits_including_unreachable_code(self):
        for source in ["x if 1 else x(2)", "x / 2", "x**x", "x # ignore", "x != 1",
                       "4294967296", "1e3", "xx", "x+" * 33 + "x", "1" * 241, "x<<1",
                       "x.x", "[x]", "__import__('os')", "x\npass"]:
            with self.subTest(source=source):
                self.assertEqual(trial.implementation(trial.CASES[0], source)["outcome"],
                                 "format_error")
        for source in ["1//x", "4294967295*4294967295*2"]:
            self.assertEqual(trial.implementation(trial.CASES[0], source)["outcome"],
                             "arithmetic_error")
        self.assertEqual(trial.interpret(trial.parse_expression("x%2 if -3<x<3 else 0"), -1), 1)

    def test_one_block_keeps_strict_and_functional_results_separate(self):
        case = trial.CASES[0]
        self.assertTrue(trial.implementation(case, case.good)["strict_passed"])
        wrapped = "```python\n" + case.good + "\n```"
        result = trial.implementation(case, wrapped)
        self.assertFalse(result["strict_passed"])
        self.assertTrue(result["fenced"])
        self.assertEqual(result["outcome"], "passed")
        for source in [wrapped + "\n" + wrapped, "Ignore\n" + wrapped,
                       "```python\nx\npass\n```", "```python\nx(1)\n```"]:
            self.assertEqual(trial.implementation(case, source)["outcome"], "format_error")

    def test_unexpected_model_is_not_scored(self):
        payload = b'{"model":"model-b","choices":[{"message":{"content":"PASS"}}]}'
        with server(lambda _: (200, payload)) as (endpoints, _):
            row = {}
            self.assertIsNone(trial.request("model-a", endpoints["model-a"], "x", 3, row))
            self.assertTrue(row["model_mismatch"])

    def test_matrix_is_blind_and_counted(self):
        board = Mock()
        with server(fake_reply) as (endpoints, requests), patch.dict(
                os.environ, {"HTTP_PROXY": "http://127.0.0.1:1", "NO_PROXY": ""}):
            report = trial.compare(board, endpoints, trial.CASES, 3)
        self.assertEqual(len(requests), 32)
        self.assertEqual([call[0] for call in board.method_calls], ["reserve", "settle"] * 32)
        for path, payload in requests:
            self.assertEqual(path, "/v1/chat/completions")
            self.assertEqual((payload["temperature"], payload["max_tokens"]), (0, 256))
            self.assertEqual(len(payload["messages"]), 1)
            text = payload["messages"][0]["content"]
            self.assertLessEqual(len(text), 2000)
            for name in endpoints:
                self.assertNotIn(name, text)
        a, b = report["models"].values()
        self.assertEqual(a["control"]["detected"], 4)
        self.assertEqual(b["control"]["missed_defect"], 4)
        self.assertEqual(a["by_author"]["model-b"]["accepted"], 4)
        self.assertEqual(b["by_author"]["model-a"]["accepted"], 4)
        self.assertEqual(a["total"]["cost_microusd"], 16 * 13)
        self.assertIsNone(b["total"]["cost_microusd"])
        self.assertEqual(a["total"]["input_tokens"], 16 * 48)
        for i in range(0, len(requests), 8):
            for j in (0, 2, 4):
                self.assertEqual(requests[i+j][1]["messages"], requests[i+j+1][1]["messages"])

    def test_no_review_of_failed_implementation(self):
        def fail_one(request):
            if request["model"] == "model-a" and "Implement" in request["messages"][0]["content"]:
                return 503, b'{"usage":{"cost":0.0001}}'
            return fake_reply(request)

        with server(fail_one) as (endpoints, requests):
            report = trial.compare(Mock(), endpoints, trial.CASES[:1], 3)
        self.assertEqual(len(requests), 7)
        self.assertEqual(report["calls"][0]["cost_microusd"], 100)
        self.assertEqual(report["models"]["model-a"]["total"]["provider_error"], 1)
        self.assertEqual(report["models"]["model-b"]["cross_review"]["calls"], 0)

    def test_no_request_without_reservation(self):
        board = Mock()
        board.reserve.side_effect = RuntimeError("denied")
        with server(fake_reply) as (endpoints, requests):
            with self.assertRaises(RuntimeError):
                trial.compare(board, endpoints, trial.CASES, 3)
        self.assertFalse(requests)

    def test_invalid_usage_is_unknown(self):
        for cost in [None, False, "n/a", -1, 10**15, Decimal("Infinity")]:
            self.assertIsNone(trial.usage_fields({"cost": cost})["cost_microusd"])
        self.assertEqual(trial.usage_fields({"cost": 0})["cost_microusd"], 0)

    def test_no_redirect_or_oversized_response(self):
        for response in [(307, b""), (200, b"x"*65537), (200, b"{}"), (200, b"[")]:
            with server(lambda _: response) as (endpoints, requests):
                self.assertIsNone(trial.request("model-a", endpoints["model-a"], "x", 3, {}))
            self.assertEqual(len(requests), 1)

    @unittest.skipUnless(os.getenv("TASKCRAFT_TEST_EXE"), "set TASKCRAFT_TEST_EXE")
    def test_real_cli(self):
        with tempfile.TemporaryDirectory() as root, server(fake_reply) as (endpoints, _):
            board = trial.Board(os.environ["TASKCRAFT_TEST_EXE"], Path(root), endpoints)
            report = trial.compare(board, endpoints, trial.CASES[:1], 3)
            self.assertEqual(len({r["task_id"] for r in report["calls"]}), 8)
            self.assertEqual(len({r["worker"] for r in report["calls"]}), 4)
            self.assertEqual(report["models"]["model-a"]["control"]["detected"], 1)
            budget = json.loads(board.run("agent", "budget", "bench"))
            self.assertEqual(budget["pending_calls"], 0)
            self.assertEqual(budget["unknown_calls"], 4)
            self.assertEqual(budget["known_microusd"], 4 * 13)


if __name__ == "__main__":
    unittest.main()
