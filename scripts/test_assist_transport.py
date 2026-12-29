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
    def test_paid_low_profiles_require_live_capabilities_and_pinned_model(self):
        for model in (wire.PAID, "mistralai/mistral-5-nano"):
            meta = dict(CAT, id=model, supported_parameters=["reasoning", "response_format", "max_tokens"],
                        reasoning={"supported_efforts": ["high", "low"]},
                        pricing={"prompt": "0.0000001", "completion": "0.00000022"})
            req = dict(client="http", model=model, text=PROMPT, route="paid",
                       reasoning_effort="low", max_tokens=3072)
            result = mock_post(req)
            result["usage"]["cost"] = 0.0000101
            with (patch.dict(os.environ, {"OPENROUTER_API_KEY": "sk-or-" + "X" * 24}),
                  patch.object(wire.http, "build_opener") as build):
                client = build.return_value
                client.open.side_effect = [BytesIO(json.dumps(data).encode()) for data in
                                           ({"data": [meta]}, result)]
                receipt = wire.run(req)
                self.assertTrue(receipt["ok"])
                self.assertEqual(receipt["cost_microusd"], 11)
                self.assertEqual(client.open.call_args_list[0].args[0].full_url, wire.API + "models/user")
                data = json.loads(client.open.call_args.args[0].data)
                self.assertEqual(data["model"], model)
                self.assertEqual(data["max_tokens"], 3072)
                self.assertEqual(data["response_format"], {"type": "json_object"})
                self.assertNotIn("temperature", data)
                self.assertEqual(data["reasoning"], {"effort": "low", "exclude": True})
                self.assertTrue(data["provider"]["require_parameters"])
                self.assertFalse(data["provider"]["allow_fallbacks"])
                self.assertEqual(data["provider"]["max_price"],
                                 {"prompt": 0.15, "completion": 0.45, "request": 0})
                for altered in (dict(meta, reasoning={}), dict(meta, supported_parameters=[]),
                                dict(meta, pricing=CAT["pricing"]),
                                dict(meta, pricing={"prompt": "0.00000016", "completion": "0.00000041"})):
                    client.reset_mock()
                    client.open.side_effect = [BytesIO(json.dumps({"data": [altered]}).encode())]
                    failed = wire.run(req)
                    self.assertTrue(failed["unsent"])
                    self.assertEqual(failed["status"], "catalog")
                    self.assertEqual(client.open.call_count, 1)

    def test_paid_low_rejects_mixed_routes_or_unsupported_options(self):
        req = dict(client="http", route="paid", model=wire.PAID, text=PROMPT,
                   reasoning_effort="low", max_tokens=1536)
        for override in (dict(model=FREE, route="free"), dict(model="vendor/paid"),
                         dict(oss=True), dict(max_tokens=3073), dict(max_tokens=True),
                         dict(reasoning_effort="high"), dict(reasoning_effort=None)):
            with self.assertRaises(ValueError), patch.object(wire.http, "build_opener") as build:
                wire.run({**req, **override})
            build.assert_not_called()
        for wanted, other in [(wire.PAID, "mistralai/mistral-5-nano"),
                              ("mistralai/mistral-5-nano", wire.PAID)]:
            reply = mock_post({"model": other})
            reply["usage"]["cost"] = 0.000071
            receipt = wire.decode(reply, wanted, "paid")
            self.assertFalse(receipt["ok"])
            self.assertEqual(receipt["cost_microusd"], 71)

    def test_legacy_paid_body_stays_unchanged(self):
        data = wire.payload(wire.PAID, PROMPT, "paid")
        self.assertNotIn("reasoning", data)
        self.assertEqual(data["temperature"], 0)
        self.assertEqual(data["max_tokens"], 1536)
        self.assertEqual(data["provider"]["max_price"], {"prompt": 0.5, "completion": 1, "request": 0})

    def test_manager_keeps_the_same_paid_model_and_caps_while_reserving_room_for_json(self):
        row = dict(CAT, id=wire.PAID, supported_parameters=["response_format", "reasoning"],
                   reasoning={"mandatory": False, "supported_efforts": ["high", "low", "none"]})
        with (patch.dict(os.environ, {"OPENROUTER_API_KEY": "sk-or-" + "X" * 24}),
              patch.object(wire.http, "build_opener") as build):
            client = build.return_value
            client.open.side_effect = [BytesIO(json.dumps(data).encode()) for data in
                                       ({"data": row}, mock_post({"model": wire.PAID}))]
            wire.run(dict(client="http", model=wire.PAID, text=PROMPT, route="paid", oss=True))
            self.assertEqual(client.open.call_args_list[0].args[0], wire.API + "model/" + wire.PAID)
            data = json.loads(client.open.call_args.args[0].data)
            self.assertEqual(data["max_tokens"], 4096)
            self.assertEqual(data["response_format"], {"type": "json_object"})
            self.assertEqual(data["reasoning"], {"effort": "low"})
            self.assertEqual(data["provider"], wire.payload(wire.PAID, PROMPT, "paid")["provider"])
            self.assertEqual(data["model"], wire.PAID)

    def test_oss_tunes_only_free_worker_requests_to_advertised_capabilities(self):
        for caps, expected, tokens in [
                ({"mandatory": False}, {"enabled": False}, 1536),
                ({"mandatory": True, "supported_efforts": ["high", "low"]}, {"effort": "low"}, 4096),
                ({"mandatory": True}, None, 4096),
                ({}, None, 1536)]:
            row = dict(CAT, reasoning=caps, supported_parameters=["reasoning", "response_format"])
            with (patch.dict(os.environ, {"OPENROUTER_API_KEY": "sk-or-" + "X" * 24}),
                  patch.object(wire.http, "build_opener") as build):
                client = build.return_value
                client.open.side_effect = [BytesIO(json.dumps(data).encode()) for data in
                                           ({"data": row}, mock_post({"model": FREE}))]
                wire.run(dict(client="http", model=FREE, text=PROMPT, route="free", oss=True))
                self.assertEqual(client.open.call_args_list[0].args[0], wire.API + "model/" + FREE)
                data = json.loads(client.open.call_args.args[0].data)
                self.assertEqual(data.get("reasoning"), expected)
                self.assertEqual(data["max_tokens"], tokens)
                self.assertEqual(data["response_format"], {"type": "json_object"})
                self.assertEqual(data["provider"]["max_price"], {"prompt": 0, "completion": 0, "request": 0})

    def test_oss_model_lookup_rejects_changed_price_or_id_without_inference(self):
        for row in [dict(CAT, id="vendor/replacement:free"), None,
                    dict(CAT, pricing={**CAT["pricing"], "completion": "0.01"})]:
            with (patch.dict(os.environ, {"OPENROUTER_API_KEY": "sk-or-" + "X" * 24}),
                  patch.object(wire.http, "build_opener") as build):
                client = build.return_value
                client.open.return_value = BytesIO(json.dumps({"data": row}).encode())
                result = wire.run(dict(client="http", model=FREE, text=PROMPT, route="free", oss=True))
                self.assertEqual(result["status"], "catalog")
                self.assertTrue(result["unsent"])
                self.assertEqual(client.open.call_count, 1)

    def test_pool_lists_distinct_free_text_workers_only(self):
        alt = dict(CAT, id="vendor/one:free", context_length=8000, supported_parameters=["tools"])
        rows = [alt, alt, CAT, dict(CAT, id="~vendor/one-latest:free"),
                dict(CAT, id="openrouter/free"), dict(CAT, id="scaledown/toolcall:free"),
                dict(CAT, id="vendor/metered:free", pricing={**CAT["pricing"], "request": "0.01"}),
                dict(CAT, id="vendor/no-price:free", pricing={"completion": "0"}),
                dict(CAT, id="vendor/bad:free", pricing={**CAT["pricing"], "prompt": "?"}),
                dict(CAT, id="vendor/audio:free", architecture={"output_modalities": ["audio"]}),
                dict(CAT, id="vendor/no-suffix"), dict(CAT, id="vendor/name:free/unsafe"), {}]
        models = wire.free_models(rows)
        self.assertEqual([row["id"] for row in models], [FREE, "vendor/one:free"])
        self.assertEqual(models[1], {"id": "vendor/one:free", "tools": True, "context": 8000})

    def test_pool_requires_qwen_before_scheduling_a_paid_plan(self):
        with (patch.dict(os.environ, {"OPENROUTER_API_KEY": "sk-or-" + "X" * 24}),
              patch.object(wire, "qwen_command", side_effect=ValueError("qwen_unavailable")),
              patch.object(wire.http, "build_opener") as build):
            result = wire.run({"action": "oss_pool"})
            self.assertEqual(result, dict(ok=False, cost_microusd=0, status="qwen_unavailable",
                                          unsent=True))
            build.return_value.open.assert_not_called()

    def test_pool_requires_paid_manager_tariff_and_never_echoes_key_data(self):
        for price, expected in [("0.00000002", True), ("0.1", False)]:
            paid = dict(CAT, id=wire.PAID, pricing={**CAT["pricing"], "prompt": price})
            usage = {"label": "hidden", "free_model_daily_requests": {"remaining": 3}}
            with (patch.dict(os.environ, {"OPENROUTER_API_KEY": "sk-or-" + "X" * 24}),
                  patch.object(wire, "qwen_command", return_value=["qwen"]),
                  patch.object(wire.http, "build_opener") as build):
                client = build.return_value
                client.open.side_effect = [BytesIO(json.dumps({"data": data}).encode())
                                           for data in ([CAT, paid], usage)]
                result = wire.run({"action": "oss_pool"})
                self.assertEqual(result["ok"], expected)
                self.assertNotIn("hidden", str(result))
                if expected:
                    self.assertEqual(result["remaining"], 3)
                    self.assertEqual(result["models"][0]["id"], FREE)
                    self.assertEqual(client.open.call_count, 2)
                    catalog = client.open.call_args_list[0].args[0]
                    self.assertEqual(getattr(catalog, "full_url", None), wire.API + "models/user")
                    self.assertTrue(catalog.has_header("Authorization"))
                    self.assertEqual(client.open.call_args.args[0].full_url, wire.API + "key")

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
