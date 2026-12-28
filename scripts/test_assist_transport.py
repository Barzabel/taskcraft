"""Offline checks for one-shot delegated calls. Optionally exercises a real isolated Qwen CLI."""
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
