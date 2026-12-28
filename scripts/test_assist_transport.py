"""Offline checks for one-shot delegated calls. Optionally exercises a real isolated Qwen CLI."""
from email.message import Message
from io import BytesIO
import json
import os
import unittest
from unittest.mock import patch

import assist_transport as wire


FREE = "nvidia/nemotron-3.5-super-vl:free"
PROMPT = "What is two plus three? Reply only with FIVE."
CAT = dict(id=FREE, pricing={"prompt": "0", "completion": "0", "request": "0"},
           architecture=dict(output_modalities=["text"]))


def mock_post(body):
    return {"model": body["model"], "choices": [{"finish_reason": "stop",
            "message": {"content": "FIVE"}}], "usage": {"cost": 0, "prompt_tokens": 23, "completion_tokens": 1}}


class Contract(unittest.TestCase):
    def rejected(self, headers, code=429, client="http", paid=False):
        response = Message()
        for key, value in headers:
            response[key] = value
        route, model = ("paid", wire.PAID) if paid else ("free", FREE)
        error = wire.HTTPError(wire.API + "chat/completions", code, "hidden", response,
                               BytesIO(b"private provider response"))
        with (patch.dict(os.environ, {"OPENROUTER_API_KEY": "sk-or-" + "X" * 24}),
              patch.object(wire.http, "build_opener") as build,
              patch.object(wire.time, "time_ns", return_value=784111700400_000_000)):
            opener = build.return_value
            catalog = json.dumps({"data": [dict(CAT, id=model)]}).encode()
            opener.open.side_effect = [BytesIO(catalog), error]
            result = wire.run(dict(client=client, model=model, text=PROMPT, route=route))
            self.assertEqual(opener.open.call_count, 2, "one catalog read and one inference")
        self.assertNotIn("private", str(result))
        self.assertNotIn("hidden", str(result))
        self.assertEqual(result["status"], f"http_{code}")
        return result

    def test_free_429_honors_seconds_or_http_date(self):
        for value, until in [("12", 784111712400), ("Sun, 06 Nov 1994 08:49:37 GMT", 784111777000),
                             ("0", 784111700400)]:
            with self.subTest(value=value):
                result = self.rejected([("retry-after", value)])
                self.assertEqual(result.get("retry"), dict(source="retry_after", until_ms=until))
                self.assertNotIn("cost_microusd", result)

    def test_free_429_only_applies_shared_reset_to_exhausted_quota(self):
        reset = ("X-RateLimit-Reset", "784111795123")
        expected = dict(source="reset", until_ms=784111795123)
        for headers in ([reset], [reset, ("X-RateLimit-Remaining", "1")],
                        [reset, ("Retry-After", "bad")]):
            self.assertEqual(self.rejected(headers).get("retry"), expected)
        exhausted = [reset, ("X-RateLimit-Remaining", "0"), ("X-RateLimit-Limit", "20")]
        self.assertEqual(self.rejected(exhausted).get("retry"), dict(expected, shared=True))
        self.assertEqual(self.rejected(exhausted + [("Retry-After", "120")]).get("retry"),
                         dict(source="retry_after", until_ms=784111820400, shared=True))

    def test_invalid_or_unrelated_hints_do_not_schedule_retries(self):
        for bad in ["-3", "1.5", "+42", "9" * 80, "Sunday", "5, 6", "5 sec", "Sun, 06 Nov 1994 08:49:37"]:
            self.assertNotIn("retry", self.rejected([("Retry-After", bad)]))
        for headers in ([("X-RateLimit-Reset", "784111799")],
                        [("Retry-After", "5"), ("Retry-after", "5")]):
            self.assertNotIn("retry", self.rejected(headers))
        headers = [("Retry-After", "42")]
        self.assertNotIn("retry", self.rejected(headers, 503))
        self.assertNotIn("retry", self.rejected(headers, paid=True))
        blocked = self.rejected([*headers, ("X-Should-Retry", "false")])
        self.assertEqual(blocked, dict(ok=False, status="http_429", retryable=False))

    @unittest.skipUnless(os.getenv("TASKCRAFT_PROBE_QWEN"), "requires installed Qwen CLI")
    def test_qwen_forwards_the_rate_limit_once(self):
        result = self.rejected([("Retry-After", "17")], client="qwen")
        self.assertEqual(result.get("retry"), dict(source="retry_after", until_ms=784111717400))
        self.assertFalse(result["ok"])
        self.assertFalse(result["qwen_echo"])

    def test_denies_nonzero_missing_and_unapproved_pricing(self):
        for price in ({"prompt": 0}, {"prompt": "0", "completion": "0", "request": "0.001"},
                      {"prompt": "0", "completion": "0", "audio": "-1"}):
            with self.assertRaises(ValueError):
                wire.verify(dict(CAT, pricing=price), FREE, "free")
        for model in ["openrouter/auto", "example/fake", "paid:online", ":free", "model:free:online"]:
            with self.assertRaises(ValueError):
                wire.verify(dict(CAT, id=model), model, "free")

    def test_exact_input_and_no_plugins(self):
        data = wire.payload(FREE, PROMPT, "free")
        self.assertEqual(data["messages"], [dict(role="user", content=PROMPT)])
        self.assertEqual(data["model"], FREE)
        self.assertFalse({"tools", "models", "plugins", "transforms"} & data.keys())
        self.assertEqual(data["provider"]["max_price"]["completion"], 0)

    def test_failure_never_turns_into_success(self):
        for reason in ("length", "tool_calls", "error"):
            response = mock_post({"model": FREE})
            response["choices"][0]["finish_reason"] = reason
            self.assertFalse(wire.decode(response, FREE, "free")["ok"])
        response = mock_post({"model": FREE})
        response["usage"]["cost"] = 0.0000001
        decoded = wire.decode(response, FREE, "free")
        self.assertFalse(decoded["ok"])
        self.assertEqual(decoded["cost_microusd"], 1)
        self.assertFalse(wire.decode(mock_post({"model": "other/paid"}), FREE, "free")["ok"])

    def test_qwen_without_upstream_is_optional(self):
        if not os.getenv("TASKCRAFT_PROBE_QWEN"):
            self.skipTest("Set TASKCRAFT_PROBE_QWEN to exercise the installed CLI against loopback")
        seen = []

        def upstream():
            seen.append(True)
            return wire.decode(mock_post({"model": FREE}), FREE, "free")

        with patch.dict(os.environ, {"OPENROUTER_API_KEY": "NEVER_SENT", "QWENCLOUD_TOKEN_PLAN_API_KEY": "NEVER_SENT"}):
            result = wire.qwen_once(FREE, PROMPT, upstream)
        self.assertEqual(seen, [True])
        self.assertTrue(result["qwen_echo"], result)
        self.assertEqual(result["text"], "FIVE")


if __name__ == "__main__":
    unittest.main()
