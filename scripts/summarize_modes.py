"""Recompute the matched TaskCraft workflow comparison from local receipts."""

import argparse
import csv
import hashlib
import json
import re
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
RECEIPTS = ROOT / "docs/modes-2026-12-29.csv"
CASES = ROOT / "examples/mode-cases.json"
MODELS = {"codex": "codex", "qwen": "qwen4-max", "deepseek": "deepseek/deepseek-v4.1-flash-1214"}
NUMBERS = """
seq attempts passed selected total_ms wait_ms to_read_ms review_ms tests_ms unit_tests
extra_cases extra_errors words
""".split()
OPTIONAL = ["backend_ms", "open_to_send_ms", "input_tokens", "output_tokens", "cost_microusd"]
FIELDS = set(NUMBERS + OPTIONAL) | {"task", "mode", "model", "prompt", "code_sha256", "reply_sha256"}


def paired(rows):
    if not rows:
        raise ValueError("empty input")
    tasks = {}
    for r in rows:
        if r["mode"] not in ("codex", "deepseek", "qwen"):
            raise ValueError("unknown mode")
        if r["total_ms"] < 0:
            raise ValueError("negative total_ms")
        g = tasks.setdefault(r["task"], {})
        if r["mode"] in g:
            raise ValueError("duplicate")
        if g and next(iter(g.values()))["prompt"] != r["prompt"]:
            raise ValueError("prompt mismatch")
        g[r["mode"]] = r
    order = ("codex", "deepseek", "qwen")
    out = {}
    for t, g in tasks.items():
        if len(g) != 3:
            raise ValueError("missing mode")
        ok = [m for m in order if g[m]["passed"]]
        best = min((g[m]["total_ms"] for m in ok), default=None)
        out[t] = [m for m in ok if g[m]["total_ms"] == best]
    return out


def mode_totals(rows):
    out = {}
    passed_times = {}
    for row in rows:
        mode = row['mode']
        if mode not in out:
            out[mode] = {'runs': 0, 'passed': 0, 'first_pass': 0, 'retries': 0, 'total_ms': 0, 'median_ms': None, 'cost_microusd': 0}
            passed_times[mode] = []
        v = out[mode]
        v['runs'] += 1
        if row['passed']:
            v['passed'] += 1
            if row['attempts'] == 1:
                v['first_pass'] += 1
            passed_times[mode].append(row['total_ms'])
        v['retries'] += row['attempts'] - 1
        v['total_ms'] += row['total_ms']
        c = row['cost_microusd']
        if c is None:
            v['cost_microusd'] = None
        elif v['cost_microusd'] is not None:
            v['cost_microusd'] += c
    for mode, v in out.items():
        xs = passed_times[mode]
        if xs:
            xs.sort()
            n = len(xs)
            if n % 2:
                v['median_ms'] = xs[n // 2]
            else:
                v['median_ms'] = (xs[n // 2 - 1] + xs[n // 2]) / 2
    return out


def load(path):
    with path.open(encoding="utf-8-sig", newline="") as stream:
        reader = csv.DictReader(stream, strict=True)
        fields = reader.fieldnames or []
        if set(fields) != FIELDS or len(fields) != len(FIELDS):
            raise ValueError("Unexpected columns")
        return list(reader)


def prompt_hashes():
    data = json.loads(CASES.read_bytes())
    hashes = {}
    for task, fields in data["tasks"].items():
        body = json.dumps(fields, sort_keys=True, ensure_ascii=False, separators=(",", ":"))
        prompt = data["instruction"] + "\n" + body
        hashes[task] = hashlib.sha256(prompt.encode("utf-8")).hexdigest()
    return hashes


def parse(raw, seq, prompts):
    def require(condition, label):
        if not condition:
            raise ValueError(f"Invalid record {seq} ({label})")

    row = dict(raw)
    require(row.keys() == FIELDS and None not in row.values(), "fields")
    mode = row["mode"]
    require(mode in MODELS and row["model"] == MODELS[mode], "model")
    require(row["prompt"] == prompts.get(row["task"]), "prompt")
    for key in ("code_sha256", "reply_sha256"):
        require(re.fullmatch(r"[a-f0-9]{64}", row[key]), key)
    for key in NUMBERS + OPTIONAL:
        value = row[key]
        if key in OPTIONAL and value == "":
            row[key] = None
        else:
            require(re.fullmatch("[0-9]+", str(value)), key)
            row[key] = int(value)
    require(row["seq"] == seq and row["attempts"] > 0, "sequence or attempts")
    require(0 <= row["selected"] <= row["passed"] <= 1, "outcome")
    require(row["tests_ms"] <= row["review_ms"], "test time")
    require(row["total_ms"] == row["wait_ms"] + row["to_read_ms"] + row["review_ms"], "time")
    require(row["extra_errors"] <= row["extra_cases"], "extra cases")
    for key in ("backend_ms", "input_tokens", "output_tokens"):
        require((row[key] is None) == (mode == "codex"), key)
    require(row["backend_ms"] is None or row["backend_ms"] <= row["wait_ms"], "backend time")
    require((row["cost_microusd"] is not None) == (mode == "deepseek"), "cost")
    require((row["open_to_send_ms"] is not None) == (mode == "qwen"), "session setup")
    return row


def summarize(raw):
    prompts = prompt_hashes()
    rows = [parse(row, i, prompts) for i, row in enumerate(raw, 1)]
    fastest = paired(rows)
    if fastest.keys() != prompts.keys():
        raise ValueError("Incomplete set of tasks")
    for task in fastest:
        if sum(r["selected"] for r in rows if r["task"] == task) != 1:
            raise ValueError(f"Expected one chosen version for {task}")
    totals = mode_totals(rows)
    for mode, total in totals.items():
        group = [r for r in rows if r["mode"] == mode]
        for field in ["wait_ms", "to_read_ms", "review_ms", "tests_ms", "unit_tests",
                      "extra_cases", "extra_errors", "selected"] + OPTIONAL[:-1]:
            values = [r[field] for r in group]
            total[field] = None if None in values else sum(values)
        total["within_120"] = sum(r["words"] <= 120 for r in group)
    return dict(total=totals, fastest=fastest)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--json", action="store_true", help="include timing breakdown and ties")
    parser.add_argument("csv", type=Path, nargs="?", default=RECEIPTS)
    args = parser.parse_args()
    try:
        report = summarize(load(args.csv))
    except (ValueError, OSError, csv.Error) as error:
        parser.error(str(error))
    if args.json:
        print(json.dumps(report, indent=2))
        return
    print("mode       passed  total_ms  median_ms  to_read_ms  review_ms  cost_uUSD")
    for mode in MODELS:
        row = report["total"][mode]
        price = row["cost_microusd"]
        median = row["median_ms"]
        print(f"{mode:10} {row['passed']}/{row['runs']} {row['total_ms']:11} "
              f"{median if median is not None else 'n/a':>10} {row['to_read_ms']:11} {row['review_ms']:10} "
              f"{price if price is not None else 'n/a':>10}")
    print("Times start at dispatch. Subscription costs are unknown.")


if __name__ == "__main__":
    main()
