"""Audit the sequential paid delegation trial without contacting a provider."""

import argparse
import csv
import json
import re
from collections import defaultdict
from pathlib import Path

RECEIPTS = Path(__file__).resolve().parents[1] / "docs/delegation-2026-12-29.csv"
STEPS = {"qwen/windows", "qwen/polish", "taskcraft/transport", "taskcraft/lookup", "taskcraft/integrate"}
ACCEPT = {"accepted", "edited"}
REJECT = {"edge_cases", "clarification", "format", "explanation", "example"}
NUMERIC = """
seq attempt passed cost_microusd input_tokens output_tokens elapsed_ms cli_ms
dispatch_ms received_ms review_start_ms review_end_ms
""".split()
COLUMNS = set(NUMERIC) | {"model", "project", "step", "method", "decision", "prompt_sha256", "answer_sha256"}


def load(path):
    with path.open(encoding="utf-8-sig", newline="") as stream:
        reader = csv.DictReader(stream, strict=True)
        fields = reader.fieldnames or []
        if set(fields) != COLUMNS or len(fields) != len(COLUMNS):
            raise ValueError("Unexpected delegation columns")
        return list(reader)


def validated(rows):
    end = 0
    prompts = set()
    history = defaultdict(list)
    for i, raw in enumerate(rows, 1):
        row = dict(raw)

        def check(condition, label):
            if not condition:
                raise ValueError(f"Invalid record {i} ({label})")

        check(row.keys() == COLUMNS and None not in row.values(), "fields")
        for key in NUMERIC:
            check(re.fullmatch(r"[0-9]+", str(row.get(key))), key)
            row[key] = int(row[key])
        for key in ("prompt_sha256", "answer_sha256"):
            check(re.fullmatch(r"[0-9a-f]{64}", row.get(key) or ""), key)
        check(row["prompt_sha256"] not in prompts, "duplicate request")
        prompts.add(row["prompt_sha256"])
        check(row["seq"] == i and row.get("model", "").strip(), "sequence or model")
        check(row.get("method") in ("test", "inspection"), "method")
        check(row.get("decision") in ACCEPT | REJECT, "decision")
        check(row["passed"] == int(row["decision"] in ACCEPT), "outcome")
        step = f"{row.get('project')}/{row.get('step')}"
        check(step in STEPS, "step")
        previous = history[step]
        check(row["attempt"] == len(previous) + 1 <= 3, "attempt")
        check(not previous or not previous[-1]["passed"], "already accepted")
        previous.append(row)
        start, receipt = row["dispatch_ms"], row["received_ms"]
        check(end <= start <= receipt <= row["review_start_ms"] < row["review_end_ms"], "clock")
        check(0 < row["elapsed_ms"] <= row["cli_ms"] <= receipt - start, "elapsed time")
        row["review_ms"] = row["review_end_ms"] - row["review_start_ms"]
        end = row["review_end_ms"]
        yield row
    if history.keys() != STEPS or any(not group[-1]["passed"] for group in history.values()):
        raise ValueError("Incomplete delegation trial")


def totals(rows):
    retries = [r for r in rows if r["attempt"] > 1]
    rejected = [r for r in rows if not r["passed"]]
    result = {key: sum(r[key] for r in rows) for key in
              ("passed", "cost_microusd", "elapsed_ms", "cli_ms", "review_ms", "input_tokens", "output_tokens")}
    return dict(result, calls=len(rows), first_pass=sum(r["passed"] for r in rows if r["attempt"] == 1),
                edited=sum(r["decision"] == "edited" for r in rows),
                retries=len(retries), retry_microusd=sum(r["cost_microusd"] for r in retries),
                retry_cli_ms=sum(r["cli_ms"] for r in retries), retry_review_ms=sum(r["review_ms"] for r in retries),
                rejected=len(rejected), rejected_microusd=sum(r["cost_microusd"] for r in rejected))


def summarize(rows):
    rows = list(validated(rows))
    total = totals(rows)
    span = rows[-1]["review_end_ms"] - rows[0]["dispatch_ms"]
    report = dict(total=total, span_ms=span, other_ms=span - total["cli_ms"] - total["review_ms"])
    for field in ("project", "step", "model"):
        groups = defaultdict(list)
        for row in rows:
            key = row[field] if field != "step" else f"{row['project']}/{row['step']}"
            groups[key].append(row)
        report["by_" + field] = {key: totals(group) for key, group in groups.items()}
    return report


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--json", action="store_true", help="include stage and model totals")
    parser.add_argument("csv", type=Path, nargs="?", default=RECEIPTS)
    args = parser.parse_args()
    try:
        report = summarize(load(args.csv))
    except (ValueError, OSError, csv.Error) as error:
        parser.error(str(error))
    if args.json:
        print(json.dumps(report, indent=2))
        return
    print("project     calls  passed  cost_uUSD  retries_uUSD  rejected_uUSD  CLI_ms  review_ms")
    for name, row in dict(report["by_project"], total=report["total"]).items():
        print(f"{name:11} {row['calls']:5} {row['passed']:7} {row['cost_microusd']:10} "
              f"{row['retry_microusd']:13} {row['rejected_microusd']:14} "
              f"{row['cli_ms']:7} {row['review_ms']:10}")
    print(f"Wall time {report['span_ms']} ms including {report['other_ms']} ms outside CLI and review")
    print("Retry costs and rejected costs overlap.")


if __name__ == "__main__":
    main()
