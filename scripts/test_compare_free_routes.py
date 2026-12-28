"""Offline checks for the free-route screen. No API credentials required."""
import json
import unittest
from unittest.mock import patch

import compare_free_routes as routes


class Screening(unittest.TestCase):
    def test_strict_grading(self):
        for case, truth in routes.ANSWERS.items():
            self.assertTrue(routes.grade(case, json.dumps(truth))["passed"])
            for bad in (dict(truth, extra=0), {}, None, "[]"):
                self.assertFalse(routes.grade(case, json.dumps(bad))["passed"])
        self.assertFalse(routes.grade("review", '{"a":[6,38,42],"b":null,"c":0}')["passed"])
        self.assertFalse(routes.grade("review", "FAILED")["json"])
        self.assertFalse(routes.grade("review", '{"a":1,"a":[6,38,42],"b":null,"c":false}')["json"])

    def test_extract_fields_does_not_involve_reasoning_or_actions(self):
        req = routes.payload("scaledown/toolcall:free", "fields", tool=True)
        params = req["tools"][0]["function"]["parameters"]
        self.assertEqual(set(params["required"]), {"ids", "label", "count"})
        self.assertEqual(routes.grade("fields", '{"ids":[7,12],"label":"needs-test","count":2}')["hits"], 3)
        self.assertEqual(routes.grade("fields", '{"ids":[],"label":"needs-test","count":2}')["missed"], ["ids"])

    def test_no_paid_client(self):
        with patch.object(routes.http, "build_opener", side_effect=AssertionError):
            for name in ("openrouter/auto", "example/paid", "test:free:online"):
                with self.assertRaises(ValueError):
                    routes.check(name, "review", "fake")

    def test_catalog_rejects_nonzero_request_cost(self):
        rows = [dict(id="demo/model:free", pricing=dict(prompt="0", completion="0", request="0.2"),
                     architecture=dict(output_modalities=["text"]))]
        with patch.object(routes.http, "urlopen") as opener:
            opener.return_value.__enter__.return_value.read.return_value = json.dumps(dict(data=rows))
            self.assertEqual(routes.catalog(), {})

    def test_tool_route_has_no_executable_action(self):
        req = routes.payload("scaledown/toolcall:free", "review", tool=True)
        self.assertEqual(len(req["tools"]), 1)
        self.assertEqual(req["tools"][0]["function"]["name"], "report")
        self.assertNotIn("plugins", req)
        self.assertEqual(routes.payload("demo/a:free", "small", short=True)["reasoning"], {"enabled": False})


if __name__ == "__main__":
    unittest.main()
