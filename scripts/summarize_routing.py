"""Verify the paired 2026-12-29 trial and replay paid routing without network calls."""

import argparse
import csv
import json
import re
from collections import defaultdict
from pathlib import Path
from statistics import median

ROOT = Path(__file__).resolve().parents[1]
RECEIPTS = ROOT / "docs/routing-2026-12-29.csv"
CASES = ROOT / "examples/routing-cases.json"
MODELS = {"deepseek/deepseek-v4.1-flash-1214": "deepseek", "mistralai/mistral-5-nano": "mistral"}
POLICIES = ("balanced", "cost", "speed")
# Frozen independently from the previous paid study. Do not fit on the new pairs.
# (prior successes / attempts, sum of microdollars, sum of milliseconds, attempts)
SEEDS = {
    "review": {"deepseek": (34 / 36, 1641, 126440, 36), "mistral": (1, 2172, 47520, 36)},
    "proposal": {"deepseek": (6 / 9, 765, 52400, 9), "mistral": (5 / 9, 1105, 22824, 9)},
    "other": {"deepseek": (.5, 2406, 178840, 45), "mistral": (.5, 3277, 70344, 45)},
}
NUMERIC = """
round position cold verified previous_passes unusable spent_microusd quality_bps estimated_microusd
estimated_ms eligible input_tokens output_tokens cost_microusd elapsed_ms cli_ms passed
""".split()


def load(path):
    with path.open(encoding="utf-8-sig", newline="") as stream:
        return list(csv.DictReader(stream))


def require(condition, label):
    if not condition:
        raise ValueError(f"Inconsistent routing trial: {label}")


def pairs(rows):
    cases = json.loads(CASES.read_bytes())
    indexed = defaultdict(list)
    for raw in rows:
        row = dict(raw)
        for key in NUMERIC:
            require(re.fullmatch(r"[0-9]+", str(row.get(key))), key)
            row[key] = int(row[key])
        for key in ("prompt_sha256", "answer_sha256"):
            require(re.fullmatch(r"[0-9a-f]{64}", row.get(key) or ""), key)
        indexed[row["id"]].append(row)
    require(set(indexed) == {case["id"] for case in cases}, "cases")
    prompts = set()
    for i, case in enumerate(cases):
        label = case["id"]
        pair = indexed[label]
        require(len(pair) == 2 and {r["model"] for r in pair} == set(MODELS), label)
        require({r["arm"] for r in pair} == {"main", "control"}, label)
        require({r["cold"] for r in pair} == {0, 1}, label)
        prompt = pair[0]["prompt_sha256"]
        require(prompt not in prompts and prompt == pair[1]["prompt_sha256"], label)
        prompts.add(prompt)
        for row in pair:
            main = row["arm"] == "main"
            require(row["round"] == 1 + i // 4, label)
            require(row["position"] == (1 if main == ((i + row["round"]) % 2 == 0) else 2), label)
            require(all(row[k] == case[k] for k in ("project", "purpose")), label)
            require(0 < row["cost_microusd"] <= 50_000 and 0 < row["elapsed_ms"] <= row["cli_ms"], label)
            require(row["status"] == ("verification_required" if main else "ok"), label)
            require(row["method"] == ("exact" if case["purpose"] == "triage" else "inspection"), label)
            require(row["passed"] in (0, 1) and (not row["passed"] or row["verdict"] == case["verdict"]), label)
        yield {MODELS[row["model"]]: row for row in pair}


def estimates(purpose, history):
    base = SEEDS.get(purpose, SEEDS["other"])
    candidates = {}
    for model, (prior, cost, ms, n) in base.items():
        past = history[purpose, model][-32:]
        passed = sum(r["passed"] for r in past)
        spent = sum(r["cost_microusd"] for r in past)
        elapsed = sum(r["elapsed_ms"] for r in past)
        weight = 4 + len(past)
        candidates[model] = dict(
            verified=len(past), previous_passes=passed, unusable=0, spent_microusd=spent,
            quality_bps=int(10000 * ((passed + 4 * prior) / weight) + .5),
            estimated_microusd=int((spent + 4 * (cost / n)) / weight + .5),
            estimated_ms=int((elapsed + 4 * (ms / n)) / weight + .5),
        )
    best = max(c["quality_bps"] for c in candidates.values())
    for c in candidates.values():
        c["eligible"] = int(c["quality_bps"] + 1000 >= best)
    return candidates


def choose(candidates, priority):
    def score(model):
        c = candidates[model]
        price = c["estimated_microusd"] / c["quality_bps"]
        delay = c["estimated_ms"] / c["quality_bps"]
        return {"balanced": price * delay, "cost": price, "speed": delay}[priority]
    return min((m for m, c in candidates.items() if c["eligible"]), key=score)


def totals(rows):
    passed = sum(r["passed"] for r in rows)
    spent = sum(r["cost_microusd"] for r in rows)
    elapsed = sum(r["elapsed_ms"] for r in rows)
    return dict(n=len(rows), passed=passed, microusd=spent, elapsed_ms=elapsed,
                median_ms=median(r["elapsed_ms"] for r in rows),
                cli_ms=sum(r["cli_ms"] for r in rows),
                microusd_per_pass=spent / passed if passed else None,
                ms_per_pass=elapsed / passed if passed else None)


def summarize(rows, exclude=()):
    history = {p: defaultdict(list) for p in POLICIES}
    choices, selected = {}, defaultdict(list)
    excluded = set(exclude)
    for pair in pairs(rows):
        ref = pair["deepseek"]
        label, purpose = ref["id"], ref["purpose"]
        picks = {name: name for name in MODELS.values()}
        picks["initial"] = choose(estimates(purpose, defaultdict(list)), "balanced")
        require(pair[picks["initial"]]["cold"], f"{label} initial selection")
        # Each round contains exactly one task per purpose. Only earlier rounds
        # of that purpose enter this calculation. Never learn from the other arm.
        for policy in POLICIES:
            candidates = estimates(purpose, history[policy])
            winner = choose(candidates, policy)
            if policy == "balanced":
                for m, fields in candidates.items():
                    for k, expected in fields.items():
                        require(pair[m][k] == expected, f"{label} {m} {k}")
                require(pair[winner]["arm"] == "main", f"{label} selected model")
            picks[policy] = winner
            history[policy][purpose, winner].append(pair[winner])
        # Filter after validation: this is a subset of the observed run, not retraining.
        if label in excluded:
            continue
        choices[label] = picks
        for strategy, winner in picks.items():
            selected[strategy].append(pair[winner])
    require(choices and excluded <= {r["id"] for r in rows}, "exclusions")
    strategies = {}
    for name, items in selected.items():
        by_purpose = {}
        for purpose in sorted({r["purpose"] for r in items}):
            by_purpose[purpose] = totals([r for r in items if r["purpose"] == purpose])
        strategies[name] = dict(**totals(items), by_purpose=by_purpose,
                                deepseek=sum(MODELS[r["model"]] == "deepseek" for r in items),
                                failed=[r["id"] for r in items if not r["passed"]])
    return dict(strategies=strategies, choices=choices,
                changed=[k for k, v in choices.items() if v["balanced"] != v["initial"]],
                total_microusd=sum(strategies[m]["microusd"] for m in MODELS.values()))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("csv", type=Path, default=RECEIPTS, nargs="?")
    parser.add_argument("--exclude", nargs="+", default=(), help="Exclude case IDs after replay")
    parser.add_argument("--json", action="store_true")
    args = parser.parse_args()
    result = summarize(load(args.csv), args.exclude)
    if args.json:
        print(json.dumps(result, indent=2))
        return
    print("strategy     pass     USD*1e6    ms        CLI ms    USD*1e6/pass    ms/pass")
    for name, r in result["strategies"].items():
        rate = f"{r['microusd_per_pass']:>13.2f}{r['ms_per_pass']:>11.1f}" if r["passed"] else "      n/a"
        print(f"{name:<12} {r['passed']:>2}/{r['n']:<2} {r['microusd']:>8} {r['elapsed_ms']:>9} {r['cli_ms']:>10}   {rate}")
    print("Changed from initial:", *result["changed"])
    print("Total microUSD in included pairs:", result["total_microusd"])


if __name__ == "__main__":
    main()
