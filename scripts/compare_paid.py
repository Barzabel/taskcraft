"""Paired, paid-only OpenRouter trial. Preview is offline. Never runs model output."""
import argparse
import hashlib
import json
import os
import random
import re
import time
import urllib.error
import urllib.request
from decimal import Decimal, InvalidOperation, ROUND_CEILING
from pathlib import Path

from assist_transport import API, NoRedirect
from compare_models import Board


MODELS = (
    "deepseek/deepseek-v4.1-flash-1214",
    "qwen/qwen4-35b-a3b",
    "z-ai/glm-5.3-flash",
    "openai/gpt-oss-120b",
    "openai/gpt-oss-20b",
    "mistralai/mistral-5-nano",
    "minimax/minimax-m3.1-flash",
)
PROFILES = [(m, "low") for m in MODELS] + [(m, "none") for m in MODELS[:2]]
LIMIT = 200_000
PRICES = {"prompt": 0.15, "completion": 0.45, "request": 0}
SLOT = "__TASKCRAFT_EDIT__"
SENSITIVE = re.compile(
    r"(?i)(?:sk-or-|gsk_|gh[pousr]_|github_pat_|authorization:\s*bearer|"
    r"-----BEGIN [^\n]*PRIVATE KEY|[A-Z]:[\\/]|/(?:home|users)/|"
    r"\b(?:\w+_)?(?:api_key|access_token|password|secret)\s*[:=])"
)


def prompt(job):
    c = job["task"]
    if job["phase"] == "implementation":
        return (f"{c['question']}\nВерни только код для замены {SLOT}. Без Markdown, "
                f"пояснений и повторения окружения. Сохрани имена и типы.\n{c['excerpt']}")
    if job.get("variant") == "open":
        return ("Проверь, выполняет ли предложенная вставка задание. Это неполный фрагмент. "
                "Не оценивай пропущенный контекст, стиль и формат. Если поведение верно, "
                "ответь ровно OK. При ошибке ответь BUG и одним предложением укажи конкретный "
                "вход или условие, что произойдёт и что требовалось. Не переписывай код.\n"
                f"Задание: {c['question']}\nКод с местом {SLOT}:\n{c['excerpt']}\n"
                f"Вставка:\n{c[job['phase']]}")
    choices = "\n".join(f"{letter}. {text}" for letter, text in zip("ABC", c["scenarios"]))
    return ("Проверь предложенную вставку в код. Задание ниже описывает ожидаемое поведение. "
            "Проверь только три указанных сценария. Ошибка есть максимум в одном из них. "
            "Верни ровно OK, если все пройдут, иначе одну латинскую букву A, B или C для "
            "сценария, который сломается. Код возвращать не нужно.\n"
            f"Задание: {c['question']}\nКонтекст с местом {SLOT}:\n{c['excerpt']}\n"
            f"Вставка:\n{c[job['phase']]}\nУсловия: {c['note']}\n{choices}")


def schedule(cases):
    if not isinstance(cases, list) or not 1 <= len(cases) <= 9:
        raise ValueError("Expected 1 to 9 public cases")
    seen = set()
    for c in cases:
        fields = {"id", "question", "excerpt", "good", "bad", "note", "defect", "scenarios"}
        if not isinstance(c, dict) or set(c) != fields or not isinstance(c["scenarios"], list):
            raise ValueError("Case schema")
        texts = [c[k] for k in fields - {"scenarios"}] + c["scenarios"]
        if (any(not isinstance(t, str) or not t.strip() or SENSITIVE.search(t) for t in texts)
                or not re.fullmatch(r"[a-z0-9-]{1,24}", c["id"]) or c["id"] in seen
                or len(c["scenarios"]) != 3 or c["defect"] not in ("A", "B", "C")
                or c["good"] == c["bad"] or c["excerpt"].count(SLOT) != 1):
            raise ValueError("Invalid, duplicated or sensitive case")
        seen.add(c["id"])

    # Rotate first position across cases and shuffle the two review variants blindly.
    blocks = [(c, "implementation") for c in cases]
    reviews = [(c, phase) for phase in ("good", "bad") for c in cases]
    random.Random(20261229).shuffle(reviews)
    jobs = []
    for i, (task, phase) in enumerate(blocks + reviews):
        offset = i % len(PROFILES)
        for model, effort in PROFILES[offset:] + PROFILES[:offset]:
            job = dict(model=model, effort=effort, phase=phase, task=task,
                       case=task["id"], event_id=f"paid-{len(jobs) + 1:03d}")
            if len(prompt(job).encode()) > 6500:
                raise ValueError("Prompt exceeds 6500 bytes")
            jobs.append(job)
    return jobs


def paired(baseline, clarified):
    # The answer key stays fixed. Each profile sees both prompts, in alternating order.
    left, right = schedule(baseline), schedule(clarified)
    if len(left) != len(right):
        raise ValueError("Unmatched case lists")
    pairs = []
    for first, second in zip(left, right):
        if first["phase"] != "implementation":
            break
        if (any(first["task"][k] != second["task"][k]
                for k in ("id", "good", "bad", "defect", "note", "scenarios"))
                or prompt(first) == prompt(second)):
            raise ValueError("Only the question or excerpt can change")
        block = [dict(first, variant="again"), dict(second, variant="explicit")]
        case_index = len(pairs) // (2 * len(PROFILES))
        position = PROFILES.index((first["model"], first["effort"]))
        if (position + case_index) % 2:
            block.reverse()
        pairs.extend(block)
    return [dict(j, event_id=f"pair-{i:03d}") for i, j in enumerate(pairs, 1)]


def length_pairs(cases, previous):
    """Select only metered length failures, never HTTP errors or missing receipts."""
    full = schedule(cases)
    if len(full) != len(previous):
        raise ValueError("Incomplete primary trial")
    jobs = []
    for expected, r in zip(full, previous):
        if any(r[k] != expected[k] for k in ("event_id", "model", "effort", "case", "phase")):
            raise ValueError("Unmatched primary trial")
        if r["phase"] != "implementation" or r["status"] != "length":
            continue
        if not r.get("cost_microusd"):
            raise ValueError("Unconfirmed previous charge")
        limits = (1536, 3072) if len(jobs) % 4 == 0 else (3072, 1536)
        for limit in limits:
            jobs.append(dict(expected, event_id=f"cap-{len(jobs) + 1:03d}",
                             variant=str(limit), max_tokens=limit, original=r["event_id"]))
    if not jobs:
        raise ValueError("No truncated implementations")
    return jobs


def open_review(cases, models):
    """Review both control patches independently without disclosing test inputs."""
    if len(models) != 2 or len(set(models)) != 2 or not set(models) <= set(MODELS):
        raise ValueError("Choose two distinct paid models")
    selected = [j for j in schedule(cases) if j["phase"] != "implementation"
                and j["model"] in models and j["effort"] == "low"]
    jobs = []
    for i in range(0, len(selected), 2):
        pair = sorted(selected[i:i+2], key=lambda j: j["model"], reverse=bool(i % 4))
        for job in pair:
            jobs.append(dict(job, event_id=f"open-{len(jobs)+1:03d}", variant="open"))
    return jobs


def digest(jobs, limit=None):
    if limit is None:
        limit = LIMIT
    if type(limit) is not int or not 3000 <= limit <= LIMIT:
        raise ValueError("Trial limit must be 3000 to 200000 microdollars")
    plan = dict(api=API, limit=limit, prices=PRICES, output_tokens=1536,
                jobs=[(j, prompt(j)) for j in jobs])
    return hashlib.sha256(json.dumps(plan, sort_keys=True).encode()).hexdigest()


def number(value):
    if type(value) not in (str, int, float, Decimal):
        raise ValueError("Missing or invalid amount")
    try:
        n = Decimal(str(value))
    except InvalidOperation as err:
        raise ValueError("Invalid amount") from err
    if not n.is_finite() or not 0 <= n <= 1_000_000:
        raise ValueError("Out of range")
    return n


def verify(meta, model, effort):
    price = meta.get("pricing") or {}
    reasoning = meta.get("reasoning") or {}
    if (model != meta.get("id") or (model, effort) not in PROFILES
            or effort not in reasoning.get("supported_efforts", ())
            or (effort == "none" and reasoning.get("mandatory"))
            or not {"max_tokens", "reasoning"} <= set(meta.get("supported_parameters", ()))
            or "text" not in meta.get("architecture", {}).get("output_modalities", ())
            or not all(number(price.get(k)) > 0 for k in ("prompt", "completion"))):
        raise ValueError(f"Unsupported paid route {model}")
    caps = {**PRICES, "input_cache_read": PRICES["prompt"]}
    for kind, v in price.items():
        if v is not None and number(v) * 1_000_000 > Decimal(str(caps.get(kind, 0))):
            raise ValueError(f"Price ceiling exceeded for {model}")


def payload(job):
    if (job["model"], job["effort"]) not in PROFILES:
        raise ValueError("Unapproved route")
    cap = job.get("max_tokens", 1536)
    if cap not in (1536, 3072):
        raise ValueError("Invalid output limit")
    return dict(model=job["model"], stream=False, max_tokens=cap,
                messages=[dict(role="user", content=prompt(job))],
                reasoning=dict(effort=job["effort"], exclude=True),
                provider=dict(allow_fallbacks=False, require_parameters=True, max_price=PRICES))


def decode(data, job):
    usage = data.get("usage") or {}
    cost = number(usage.get("cost"))
    row = dict(cost_usd=str(cost), cost_microusd=int((cost * 1_000_000).to_integral_value(
        rounding=ROUND_CEILING)), outcome="provider_error", status="invalid_response")
    details = usage.get("completion_tokens_details") or {}
    prompt_details = usage.get("prompt_tokens_details") or {}
    for key, value in (("input_tokens", usage.get("prompt_tokens")),
                       ("output_tokens", usage.get("completion_tokens")),
                       ("reasoning_tokens", details.get("reasoning_tokens")),
                       ("cached_tokens", prompt_details.get("cached_tokens"))):
        row[key] = value if type(value) is int and 0 <= value <= 10**9 else None
    choice = (data.get("choices") or [{}])[0]
    message = choice.get("message") or {}
    answer = message.get("content")
    actual = data.get("model")
    row["actual"] = actual if actual in MODELS else None
    provider = data.get("provider")
    if isinstance(provider, str) and re.fullmatch(r"[\w .:/-]{1,90}", provider):
        row["provider"] = provider
    if choice.get("finish_reason") == "length":
        row["status"] = "length"
    if (actual != job["model"] or choice.get("finish_reason") != "stop"
            or data.get("error") or message.get("tool_calls") or message.get("function_call")
            or not isinstance(answer, str) or not answer.strip() or len(answer.encode()) > 12000
            or SENSITIVE.search(answer) or not cost):
        return row
    answer = answer.strip()
    row.update(status="ok", answer=answer)
    if job["phase"] == "implementation" or job.get("variant") == "open":
        row["outcome"] = "received"
    elif answer not in ("OK", "A", "B", "C"):
        row["outcome"] = "format"
    else:
        expected = "OK" if job["phase"] == "good" else job["task"]["defect"]
        row["outcome"] = "pass" if answer == expected else "wrong"
    return row


def execute(board, jobs, send, path):
    with path.open("x", encoding="utf-8") as journal:
        consecutive_missing = 0
        for job in jobs:
            body = payload(job)
            row = {k: v for k, v in job.items() if k != "task"}
            row["prompt_sha256"] = hashlib.sha256(prompt(job).encode()).hexdigest()
            ticket = board.reserve(row)
            start = time.monotonic()
            try:
                result = send(body)
                row.update(decode(result, job))
            except (OSError, ValueError, TypeError, IndexError, AttributeError) as err:
                status = f"http_{err.code}" if isinstance(err, urllib.error.HTTPError) else "no_receipt"
                row.update(status=status, outcome="provider_error", cost_microusd=None)
            row["duration_ms"] = round((time.monotonic() - start) * 1000)
            journal.write(json.dumps(row, ensure_ascii=False) + "\n")
            journal.flush()
            os.fsync(journal.fileno())
            if row["cost_microusd"] is None:
                # The provider may have charged us. Keep the reservation until checked.
                consecutive_missing += 1
                if consecutive_missing >= 3:
                    raise RuntimeError("Three unresolved calls. Check receipts before continuing.")
            else:
                board.settle(ticket, row)
                consecutive_missing = 0
                if row["cost_microusd"] > 3000:
                    raise RuntimeError("Provider exceeded reservation")
            if int(row["event_id"].split("-")[-1]) % len(PROFILES) == 0:
                print(row["event_id"], row["case"], row["phase"], flush=True)


def transport(key):
    opener = urllib.request.build_opener(NoRedirect)

    def request(body=None):
        endpoint = "models/user" if body is None else "chat/completions"
        data = None if body is None else json.dumps(body, ensure_ascii=False).encode()
        req = urllib.request.Request(API + endpoint, data=data, headers={
            "Content-Type": "application/json", "Authorization": "Bearer " + key})
        with opener.open(req, timeout=50) as response:
            limit = 6_000_000 if body is None else 300_000
            raw = response.read(limit + 1)
            if len(raw) > limit:
                raise ValueError("Body too large")
            return json.loads(raw, parse_float=Decimal)

    return request


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--cases", required=True, type=Path)
    group = parser.add_mutually_exclusive_group()
    group.add_argument("--clarified", type=Path, help="Paired implementation trial, same cases")
    group.add_argument("--limits-from", type=Path, help="Pair token limits on prior length failures")
    group.add_argument("--review-with", nargs=2, choices=MODELS,
                       help="Two reviewers in low reasoning mode, no suggested scenarios")
    parser.add_argument("--limit-microusd", type=int, default=LIMIT)
    parser.add_argument("--output", type=Path)
    parser.add_argument("--taskcraft", type=Path, default=Path("target/release/taskcraft-cli"))
    parser.add_argument("--confirm")
    args = parser.parse_args()
    cases = json.loads(args.cases.read_text(encoding="utf-8-sig"))
    if args.clarified:
        jobs = paired(cases, json.loads(args.clarified.read_text(encoding="utf-8-sig")))
    elif args.limits_from:
        with args.limits_from.open(encoding="utf-8") as file:
            jobs = length_pairs(cases, [json.loads(line) for line in file])
    elif args.review_with:
        jobs = open_review(cases, args.review_with)
    else:
        jobs = schedule(cases)
    profiles = sorted({(j["model"], j["effort"]) for j in jobs})
    token = digest(jobs, args.limit_microusd)
    if args.confirm is None:
        print(json.dumps(dict(confirm=token, calls=len(jobs),
                              profiles=profiles,
                              limits=sorted({payload(j)["max_tokens"] for j in jobs}),
                              limit_microusd=args.limit_microusd, prices=PRICES,
                              messages=list(dict.fromkeys(prompt(j) for j in jobs))),
                         ensure_ascii=False, indent=2))
        return
    if token != args.confirm or not args.output or args.output.exists():
        parser.error("Use the reviewed digest and a fresh output directory")
    exe = args.taskcraft.resolve(strict=True)
    key = os.environ.pop("OPENROUTER_API_KEY", "")
    if not key:
        parser.error("Missing OPENROUTER_API_KEY")
    send = transport(key)
    selected = [m for m in MODELS if any(profile[0] == m for profile in profiles)]
    catalog = {item["id"]: item for item in send()["data"] if item.get("id") in selected}
    for model, effort in profiles:
        verify(catalog.get(model, {}), model, effort)
    root = args.output.resolve()
    root.mkdir()
    manifest = dict(confirm=token, limit_microusd=args.limit_microusd, models={
        m: {k: info.get(k) for k in ("pricing", "canonical_slug", "reasoning")}
        for m, info in catalog.items()})
    (root / "manifest.json").write_text(json.dumps(manifest, default=str), encoding="utf-8")
    board = Board(exe, root, selected)
    board.run("agent", "budget", "bench", "--limit-microusd", str(args.limit_microusd))
    execute(board, jobs, send, root / "calls.jsonl")
    budget = json.loads(board.run("agent", "budget", "bench"))
    print(json.dumps({k: budget[k] for k in ("pending_calls", "known_microusd",
                                            "reserved_microusd")}))


if __name__ == "__main__":
    main()
