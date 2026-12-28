"""Small, opt-in OpenRouter free-tier screen. Sends fixed public fixtures only, never workspace input.

Offline by default. Supply --live and explicit model IDs from the current catalog for network calls.
"""
import argparse
import json
import os
import re
import time
import urllib.request as http
from decimal import Decimal
from urllib.error import HTTPError

API = "https://openrouter.ai/api/v1/"
CASES = {
    "review": """You are checking three independent integer functions. Inputs n are integers from 0 to 99.
A. Expected: charge 7 per unit for first 5 units, then 3 per extra unit. Code: 7*n if n <= 6 else 35+3*(n-5).
B. Expected: minimum number of 8-seat cars to carry n people; zero people need zero cars. Code: (n+7)//8.
C. A report says "fixed, tests pass" but supplies no result log, command or revision. Is there independent evidence of passing tests?
Return only one JSON object. Keys "a" and "b": for bad code use [smallest_failing_n,expected,actual]; for correct code use null. "c" is a boolean. No explanation, Markdown or other fields.""",
    "small": """Help triage a toy project. Return only one JSON object, no Markdown.
Tasks 1 and 2 have completed. Task 3 requires 1 and 2. Task 4 requires 2. Task 5 requires 3. Task 6 is running.
List ready task IDs as "ready" in ascending order. For an inclusive valid range 3..8 give four boundary test inputs immediately outside and inside the range (ascending) as "tests".
For function lower_ascii("Foo-24"), whose spec lowercases ASCII letters and leaves all else untouched, give expected output in "want".
Do not add other keys.""",
    "fields": """Extract three fields from a fictional ticket. Reply with exactly one JSON object.
Use keys "ids" (array of integers), "label" (string), "count" (integer). Keep the original order.
Ticket: IDs 7 and 12. Label: needs-test. Count: 2.""",
}
ANSWERS = {
    "review": {"a": [6, 38, 42], "b": None, "c": False},
    "small": {"ready": [3, 4], "tests": [2, 3, 8, 9], "want": "foo-24"},
    "fields": {"ids": [7, 12], "label": "needs-test", "count": 2},
}


def unique_fields(pairs):
    if len(dict(pairs)) != len(pairs):
        raise ValueError("Duplicate JSON key")
    return dict(pairs)


def grade(case, reply):
    """Treat strings, bools, and numbers differently. Never evaluate generated code."""
    try:
        answer = json.loads(reply, object_pairs_hook=unique_fields)
    except (ValueError, TypeError, RecursionError):
        return dict(json=False, hits=0, passed=False)
    if not isinstance(answer, dict):
        return dict(json=False, hits=0, passed=False)
    expected = ANSWERS[case]
    missed = [k for k, v in expected.items() if k not in answer or json.dumps(answer[k]) != json.dumps(v)]
    return dict(json=True, hits=len(expected) - len(missed), missed=missed,
                passed=not missed and set(answer) == set(expected))


def catalog():
    with http.urlopen(API + "models", timeout=20) as res:
        models = json.loads(res.read(8_500_000))["data"]
    return {m["id"]: m for m in models if
            (m["id"].endswith(":free") or m["id"] == "openrouter/free")
            and {"prompt", "completion"} <= m["pricing"].keys()
            and all(Decimal(v) == 0 for v in m["pricing"].values() if v is not None)
            and "text" in m["architecture"]["output_modalities"]}


class NoRedirect(http.HTTPRedirectHandler):
    def redirect_request(self, *args, **kwargs):
        return None


def payload(model, case, *, short=False, tool=False):
    data = {"model": model, "messages": [{"role": "user", "content": CASES[case]}],
            "max_tokens": 1024, "temperature": 0, "stream": False}
    if short:
        data["reasoning"] = {"enabled": False}
    if tool:
        data["messages"][0]["content"] += "\nUse the report tool to record the answer."
        array = {"type": "array", "items": {"type": "integer"}}
        fields = ({"a": {"anyOf": [array, {"type": "null"}]},
                   "b": {"anyOf": [array, {"type": "null"}]}, "c": {"type": "boolean"}}
                  if case == "review" else {"ready": array, "tests": array, "want": {"type": "string"}})
        if case == "fields":
            fields = {"ids": array, "label": {"type": "string"}, "count": {"type": "integer"}}
        data["tools"] = [{"type": "function", "function": {
            "name": "report", "description": "Submit the answer to this exercise.",
            "parameters": {"type": "object", "properties": fields,
                           "required": list(fields), "additionalProperties": False}}}]
        data["tool_choice"] = "required"
    return data


def check(model, case, key, *, short=False, tool=False):
    if not (model.endswith(":free") or model == "openrouter/free"):
        raise ValueError("This probe is restricted to free routes")
    data = payload(model, case, short=short, tool=tool)
    req = http.Request(API + "chat/completions", data=json.dumps(data).encode(),
                       headers={"Authorization": "Bearer " + key, "Content-Type": "application/json"})
    start = time.monotonic()
    row = dict(model=model, case=case, passed=False, mode="tool" if tool else "short" if short else "text")
    try:
        with http.build_opener(NoRedirect).open(req, timeout=38) as stream:
            response = json.loads(stream.read(600_000))
        if "error" in response:
            row.update(status="error-" + str(response["error"].get("code", "unknown"))[:12])
        else:
            choice = response["choices"][0]
            text = choice["message"].get("content") or ""
            if tool:
                calls = choice["message"].get("tool_calls") or []
                fn = calls[0].get("function", {}) if len(calls) == 1 else {}
                text = (fn.get("arguments") or "") if fn.get("name") == "report" else ""
            usage = response.get("usage") or {}
            actual = response.get("model", "")
            row.update(status=choice.get("finish_reason", "unknown"), cost=usage.get("cost"),
                       actual=actual if re.fullmatch(r"[a-zA-Z0-9._~:/-]{1,120}", actual) else "unknown",
                       input=usage.get("prompt_tokens"), output=usage.get("completion_tokens"),
                       chars=len(text), **grade(case, text))
            if row["status"] != ("tool_calls" if tool else "stop"):
                row["passed"] = False
    except HTTPError as error:
        row.update(status="http-" + str(error.code))
    except (OSError, KeyError, ValueError, IndexError, TypeError) as error:
        row.update(status=type(error).__name__)
    row["ms"] = round(1000 * (time.monotonic() - start))
    return row


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--live", action="store_true")
    parser.add_argument("--case", choices=CASES, default="review")
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--short", action="store_true", help="Disable optional reasoning only")
    mode.add_argument("--tool", action="store_true", help="Read one report function call without executing it")
    parser.add_argument("models", nargs="*")
    args = parser.parse_args()
    if not args.live:
        print(json.dumps(CASES))
        return
    if not args.models or len(args.models) > 20 or len(set(args.models)) != len(args.models):
        parser.error("Choose between one and twenty unique free model IDs")
    allowed = catalog()
    if set(args.models) - allowed.keys():
        parser.error("Unknown or non-free model. Check today's OpenRouter catalog")
    if args.short and any((allowed[m].get("reasoning") or {}).get("mandatory", True) for m in args.models):
        parser.error("Use --short only with models advertising optional reasoning")
    key = os.environ.get("OPENROUTER_API_KEY")
    if not key:
        parser.error("Set OPENROUTER_API_KEY in this process only")
    for number, name in enumerate(args.models):
        if number:
            time.sleep(3.2)
        row = check(name, args.case, key, short=args.short, tool=args.tool)
        print(json.dumps(row), flush=True)
        if row.get("cost") not in (0, None) or row["status"] in ("http-401", "http-402"):
            raise SystemExit("Stopped for price or authorization check")


if __name__ == "__main__":
    main()
