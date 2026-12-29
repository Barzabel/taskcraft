"""Recompute the paid comparison from a public, scored CSV. No code execution or network."""
import argparse
import csv
import json
import re
from collections import defaultdict
from decimal import Decimal, ROUND_CEILING
from pathlib import Path
from statistics import median


def first_label(answer):
    """For the advisory metric only, accept a complete first line, possibly bold."""
    first = (answer or "").strip().split("\n", 1)[0].strip()
    match = re.fullmatch(r"(?:(OK|[ABC])|\*\*(OK|[ABC])\*\*)", first)
    return (match[1] or match[2]) if match else ""


def validate(row):
    if int(row["duration_ms"]) < 0:
        raise ValueError("Negative duration")
    if row["cost_usd"] or row["cost_microusd"]:
        usd = Decimal(row["cost_usd"])
        if (not usd.is_finite() or usd < 0 or
                int(row["cost_microusd"]) != (usd * 1_000_000).to_integral_value(ROUND_CEILING)):
            raise ValueError("Inconsistent cost")
    if row["status"] != "ok":
        if row["label"] or row["check"] != row["status"]:
            raise ValueError("Failed transport cannot be scored")
        return
    if row["variant"] == "open":
        expected = {"good": "OK", "bad": "BUG"}.get(row["phase"])
        if (not expected or row["label"] not in ("OK", "BUG", "")
                or row["check"] not in ("pass", "wrong", "format")
                or (row["check"] == "pass" and row["label"] != expected)):
            raise ValueError("Incorrect open review grade")
        return
    if row["phase"] == "implementation":
        if row["label"] or row["expected"] or (
                row["check"] == "pass" and row["form"] not in ("fence", "raw")):
            raise ValueError("Incorrect implementation record")
        return
    valid = ("OK",) if row["phase"] == "good" else ("A", "B", "C")
    if row["expected"] not in valid or row["label"] not in ("", "OK", "A", "B", "C"):
        raise ValueError("Unknown verdict")
    strict = row["form"] == "raw"
    if strict and not row["label"]:
        raise ValueError("Empty strict verdict")
    check = "pass" if row["label"] == row["expected"] else "wrong"
    if row["check"] != (check if strict else "format"):
        raise ValueError("Incorrect verdict grade")


def cost(rows):
    if any(not r["cost_usd"] for r in rows):
        return None, None
    return (str(sum(Decimal(r["cost_usd"]) for r in rows)),
            sum(int(r["cost_microusd"]) for r in rows))


def stats(rows):
    code = [r for r in rows if r["phase"] == "implementation"]
    review = [r for r in rows if r["phase"] != "implementation"]
    working = [r for r in code if r["check"] == "pass"]
    good = {r["case"] for r in review if r["phase"] == "good" and r["label"] == "OK"}
    caught = {r["case"] for r in review if r["phase"] == "bad" and r["label"] == r["expected"]}
    usd, micro = cost(rows)
    durations = sorted(int(r["duration_ms"]) for r in rows)
    return dict(calls=len(rows), usd=usd, micro=micro, ms=sum(durations), median_ms=median(durations),
                p90_ms=durations[(9 * len(rows) - 1) // 10],
                code=len(working), direct=sum(r["form"] == "raw" for r in working),
                dev_calls=len(code), dev_micro=cost(code)[1],
                dev_ms=sum(int(r["duration_ms"]) for r in code),
                strict=sum(r["check"] == "pass" for r in review),
                leading=len(good) + len(caught), detected=len(caught), pairs=len(good & caught),
                false_alarms=sum(r["phase"] == "good" and r["label"] in ("A", "B", "C")
                                 for r in review),
                review_calls=len(review), review_micro=cost(review)[1],
                review_ms=sum(int(r["duration_ms"]) for r in review),
                no_label=sum(not r["label"] for r in review),
                unavailable=sum(r["status"] != "ok" for r in rows))


def summarize_limits(rows):
    # Only previously truncated implementations were retried, a sparse set of profiles.
    pairs = defaultdict(dict)
    seen = set()
    for r in rows:
        key = (r["model"], r["effort"], r["case"])
        cap = r["variant"]
        if (cap not in ("1536", "3072") or r["phase"] != "implementation"
                or cap in pairs[key] or not r.get("original")):
            raise ValueError("Invalid output limit trial")
        pairs[key][cap] = r
    for pair in pairs.values():
        if set(pair) != {"1536", "3072"}:
            raise ValueError("Missing output limit")
        base, extended = pair["1536"], pair["3072"]
        if (base["original"] in seen or base["original"] != extended["original"]
                or base["prompt_sha256"] != extended["prompt_sha256"]):
            raise ValueError("Unmatched original attempt")
        seen.add(base["original"])
    return [dict(variant=cap, **stats([p[cap] for p in pairs.values()]))
            for cap in ("1536", "3072")]


def open_stats(rows):
    # A BUG label alone does not establish that the proposed example is valid.
    good = {r["case"] for r in rows if r["phase"] == "good" and r["check"] == "pass"}
    caught = {r["case"] for r in rows if r["phase"] == "bad" and r["check"] == "pass"}
    usd, micro = cost(rows)
    return dict(calls=len(rows), usd=usd, micro=micro, ms=sum(int(r["duration_ms"]) for r in rows),
                verified=len(good) + len(caught), detected=len(caught), pairs=len(good & caught))


def summarize(rows):
    rows = list(rows)
    if len({r["event_id"] for r in rows}) != len(rows):
        raise ValueError("Duplicate attempt")
    for r in rows:
        validate(r)
    variants = {r["variant"] for r in rows}
    if variants & {"1536", "3072"}:
        return summarize_limits(rows)
    groups = defaultdict(list)
    tasks = defaultdict(dict)
    for r in rows:
        profile = (r["model"], r["effort"])
        slot = (r["variant"], r["case"], r["phase"])
        if slot in tasks[profile]:
            raise ValueError("Duplicate attempt")
        tasks[profile][slot] = (r["prompt_sha256"], r.get("expected"))
        groups[(r["variant"],) + profile].append(r)

    reference = next(iter(tasks.values()), {})
    cases = {case for _, case, _ in reference}
    roles = {("main", p) for p in ("implementation", "good", "bad")}
    summarize_group = stats
    if variants == {"open"}:
        if len(tasks) != 2 or any(effort != "low" for _, effort in tasks):
            raise ValueError("Open review requires two low-effort profiles")
        roles = {("open", "good"), ("open", "bad")}
        summarize_group = open_stats
    elif variants != {"main"}:
        roles = {("again", "implementation"), ("explicit", "implementation")}
    required = {(v, case, p) for case in cases for v, p in roles}
    if not cases or set(reference) != required or any(t != reference for t in tasks.values()):
        raise ValueError("Incomplete matrix or mismatched prompts")
    return [dict(variant=v, model=m, effort=e, **summarize_group(group))
            for (v, m, e), group in sorted(groups.items())]


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("csv", type=Path)
    args = parser.parse_args()
    with args.csv.open(encoding="utf-8-sig", newline="") as file:
        print(json.dumps(summarize(csv.DictReader(file)), indent=2))
