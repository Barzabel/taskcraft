"""Run a bounded implementation and blind review trial against loopback servers."""

import argparse
import ast
import http.client
import json
import operator
import os
import re
import subprocess
import tempfile
import time
from dataclasses import dataclass
from decimal import Decimal, ROUND_HALF_UP
from pathlib import Path
from typing import Callable


@dataclass(frozen=True)
class Case:
    name: str
    domain: range
    spec: str
    oracle: Callable[[int], int]
    good: str
    bad: str

    def prompt(self):
        return f"Integer x in [{self.domain.start}, {self.domain.stop - 1}]. {self.spec}"


CASES = (
    Case("boxes", range(101), "Return the fewest boxes of capacity 6 for x items.",
         lambda x: x // 6 + bool(x % 6), "(x + 5) // 6", "x // 6 + 1"),
    Case("zigzag", range(-50, 51),
         "Return the zero-based index of x in 0, -1, 1, -2, 2, -3, 3, ...",
         lambda x: 2 * abs(x) - (x < 0),
         "-2*x - 1 if x < 0 else 2*x", "-2*x if x < 0 else 2*x"),
    Case("tariff", range(101),
         "Return total cost for x units. First 8 units are free, next 12 cost 3 each, "
         "each additional unit costs 2.",
         lambda x: sum(0 if i < 8 else 3 if i < 20 else 2 for i in range(x)),
         "0 if x <= 8 else (x-8)*3 if x <= 20 else 36+(x-20)*2",
         "0 if x <= 8 else (x-8)*3 if x <= 20 else 36+(x-19)*2"),
    Case("nearest", range(-50, 51),
         "Return the nearest multiple of 4 to x. At ties choose the one farther from zero.",
         lambda x: min(range(-52, 53, 4), key=lambda y: (abs(y-x), -abs(y))),
         "((x+2)//4)*4 if x >= 0 else -((-x+2)//4)*4", "((x+2)//4)*4"),
)

OPS = {ast.Add: operator.add, ast.Sub: operator.sub, ast.Mult: operator.mul,
       ast.FloorDiv: operator.floordiv, ast.Mod: operator.mod,
       ast.USub: operator.neg, ast.UAdd: operator.pos}
COMPARE = {ast.Eq: operator.eq, ast.NotEq: operator.ne, ast.Lt: operator.lt,
           ast.LtE: operator.le, ast.Gt: operator.gt, ast.GtE: operator.ge}
ALLOWED = {ast.BinOp, ast.UnaryOp, ast.IfExp, ast.Compare, ast.Constant,
           ast.Name, ast.Load, *OPS, *COMPARE}


def parse_expression(source):
    # Bound parser input before parsing. Validate both branches, even unreachable ones.
    if not re.fullmatch(r"[xifels0-9 +*/%<>=!()\-]{1,240}", source):
        raise ValueError
    tree = ast.parse(source, mode="eval").body
    for index, node in enumerate(ast.walk(tree)):
        if index >= 96 or type(node) not in ALLOWED:
            raise ValueError
        if isinstance(node, ast.Name) and node.id != "x":
            raise ValueError
        if isinstance(node, ast.Constant) and (
                type(node.value) is not int or node.value.bit_length() > 32):
            raise ValueError
    return tree


def interpret(node, x):
    if isinstance(node, ast.Constant):
        return node.value
    if isinstance(node, ast.Name):
        return x
    if isinstance(node, ast.IfExp):
        return interpret(node.body if interpret(node.test, x) else node.orelse, x)
    if isinstance(node, ast.Compare):
        left = interpret(node.left, x)
        for op, right in zip(node.ops, node.comparators):
            value = interpret(right, x)
            if not COMPARE[type(op)](left, value):
                return False
            left = value
        return True
    if isinstance(node, ast.UnaryOp):
        result = OPS[type(node.op)](interpret(node.operand, x))
    elif isinstance(node, ast.BinOp):
        result = OPS[type(node.op)](interpret(node.left, x), interpret(node.right, x))
    else:
        raise ValueError
    if result.bit_length() > 64:
        raise OverflowError
    return result


def implementation(case, reply):
    # Keep strict instruction following measurable even if an endpoint always
    # wraps code in Markdown. Only one line inside one entire block is eligible.
    block = re.fullmatch(r"```(?:python|py)?\r?\n([^\r\n]{1,240})\r?\n```", reply)
    result = check_expression(case, block.group(1) if block else reply)
    return dict(result, fenced=bool(block),
                strict_passed=not block and result["outcome"] == "passed")


def check_expression(case, reply):
    try:
        tree = parse_expression(reply)
        for x in case.domain:
            result = interpret(tree, x)
            if type(result) is not int:
                return {"outcome": "format_error"}
            expected = case.oracle(x)
            if result != expected:
                return {"outcome": "wrong_answer", "counterexample": x,
                        "expected": expected, "actual": result}
    except ArithmeticError:
        return {"outcome": "arithmetic_error"}
    except (SyntaxError, ValueError, RecursionError):
        return {"outcome": "format_error"}
    expression = ast.unparse(tree)
    return {"outcome": "passed", "expression": expression if len(expression) <= 240 else reply}


def review(case, candidate, correct, reply):
    if reply == "PASS":
        return {"outcome": "accepted" if correct else "missed_defect"}
    match = re.fullmatch(r"FAIL (-?[0-9]{1,20}) (-?[0-9]{1,20}) (-?[0-9]{1,20})", reply)
    if not match:
        return {"outcome": "format_error"}
    x, expected, actual = map(int, match.groups())
    verified = (x in case.domain and expected != actual and case.oracle(x) == expected
                and interpret(parse_expression(candidate), x) == actual)
    outcome = "false_return" if correct else "detected" if verified else "wrong_reason"
    return {"outcome": outcome, "witness": [x, expected, actual], "verified": verified}


def prompt(case, candidate=None):
    if candidate is None:
        instruction = (
            "Implement this function. Output ONLY one Python integer expression in x "
            "(max 240 characters). Use decimal integers, parentheses, + - * // %, "
            "comparisons and if ... else only. No calls, assignment, comments or markdown."
        )
    else:
        instruction = (
            f"Review this Python expression: {candidate}\n"
            "If correct for every input, output exactly PASS. Otherwise give one "
            "counterexample as FAIL x expected actual, replacing x, expected result "
            "and actual result with decimal integers separated by single spaces. "
            "No explanation or markdown."
        )
    return case.prompt() + "\n" + instruction


def usage_fields(usage):
    def tokens(key):
        n = usage.get(key)
        return n if type(n) is int and 0 <= n <= 10**12 else None

    cost = usage.get("cost")
    price = None
    if type(cost) in (int, Decimal) and 0 <= cost <= 10**6:
        price = int((Decimal(cost) * 10**6).to_integral_value(rounding=ROUND_HALF_UP))
    return {"input_tokens": tokens("prompt_tokens"),
            "output_tokens": tokens("completion_tokens"), "cost_microusd": price}


def request(model, port, message, timeout, row):
    body = json.dumps({"model": model, "temperature": 0, "max_tokens": 256,
                       "messages": [{"role": "user", "content": message}]})
    # A direct connection cannot inherit proxy settings or follow redirects.
    connection = http.client.HTTPConnection("127.0.0.1", port, timeout=timeout)
    start = time.monotonic()
    row.update(usage_fields({}))
    try:
        connection.request("POST", "/v1/chat/completions", body,
                           {"Content-Type": "application/json"})
        response = connection.getresponse()
        row["http_status"] = response.status
        data = response.read(65537)
        if len(data) > 65536:
            return None
        payload = json.loads(data, parse_float=Decimal)
        if not isinstance(payload, dict):
            return None
        if isinstance(payload.get("usage"), dict):
            row.update(usage_fields(payload["usage"]))
        if response.status != 200:
            return None
        if isinstance(payload.get("model"), str):
            row["response_model"] = payload["model"][:128]
            if payload["model"] != model:
                row["model_mismatch"] = True
                return None
        choice = payload["choices"][0]
        if choice.get("finish_reason") not in (None, "stop"):
            return None
        content = choice["message"]["content"]
        return content.strip() if isinstance(content, str) else None
    except (http.client.HTTPException, OSError, ValueError, KeyError, IndexError,
            AttributeError, TypeError, RecursionError, ArithmeticError):
        return None
    finally:
        row["duration_ms"] = round((time.monotonic() - start) * 1000)
        connection.close()


class Board:
    """Each operation runs in a fresh CLI process against the same isolated project."""

    def __init__(self, exe, root, models):
        self.exe = exe
        self.env = {k: v for k, v in os.environ.items() if not k.startswith("TASKCRAFT_")}
        self.env.update(TASKCRAFT_DATA_DIR=str(root / "projects"),
                        TASKCRAFT_LOCAL_DIR=str(root / "local"),
                        TASKCRAFT_MODELS=str(root / "models.json"))
        self.run("project", "create", "bench")
        self.workers = {}
        for i, model in enumerate(models):
            for role in ("developer", "tester"):
                worker = f"{role}-{i}"
                self.run("agent", "register", "bench", "--agent-id", worker,
                         "--role", role, "--lease-ttl", "86400")
                self.workers[model, role] = worker

    def run(self, *args):
        result = subprocess.run([self.exe, *args], env=self.env, capture_output=True,
                                encoding="utf-8", timeout=30)
        if result.returncode:
            raise RuntimeError(f"TaskCraft {args[:2]} failed: {result.stderr[:400]}")
        return result.stdout

    def reserve(self, row):
        author = row["phase"] == "implementation"
        worker = self.workers[row["model"], "developer" if author else "tester"]
        title = f'{row["case"]} {row["phase"]} {row["event_id"]}'
        receipt = self.run("task", "create", "bench", title, "--status", "pending",
                           "--work-type", "development" if author else "testing",
                           "--owner", worker)
        task_id = receipt.split()[0].removeprefix("#")
        command = ("agent", "work", "bench", "--agent", worker, "--local")
        taken = json.loads(self.run(*command, "take", "--id", task_id, "--lease-ttl", "3600"))
        row.update(task_id=taken["id"], attempt=taken["attempt"], worker=worker)
        attempt = ("--id", task_id, "--attempt", str(taken["attempt"]))
        self.run(*command, "reserve", *attempt, "--event-id", row["event_id"],
                 "--max-microusd", "3000")
        return command, attempt

    def settle(self, ticket, row):
        command, attempt = ticket
        fields = []
        for key in ("input_tokens", "output_tokens", "cost_microusd", "duration_ms"):
            if row[key] is not None:
                fields.extend(["--" + key.replace("_", "-"), str(row[key])])
        if row["outcome"] == "provider_error":
            fields.append("--failed")
        self.run(*command, "usage", *attempt, "--event-id", row["event_id"],
                 "--model", row["model"], *fields)
        self.run(*command, "finish", *attempt, "--result", row["outcome"])


def totals(rows):
    result = {"calls": len(rows)}
    for key in ("input_tokens", "output_tokens", "cost_microusd", "duration_ms"):
        values = [r[key] for r in rows]
        result[key] = sum(values) if values and None not in values else None
    result["priced_calls"] = sum(r["cost_microusd"] is not None for r in rows)
    result["strict_passed"] = sum(bool(r.get("strict_passed")) for r in rows)
    result["fenced"] = sum(bool(r.get("fenced")) for r in rows)
    for outcome in ("passed", "wrong_answer", "arithmetic_error", "accepted", "detected",
                    "wrong_reason", "missed_defect", "false_return", "format_error",
                    "provider_error"):
        result[outcome] = sum(r["outcome"] == outcome for r in rows)
    return result


def compare(board, endpoints, cases, timeout):
    rows = []

    def call(model, phase, candidate=None, correct=None, author=None):
        message = prompt(case, candidate)
        if len(message) > 2000:
            raise ValueError("Prompt exceeds 2000 characters")
        row = dict(model=model, phase=phase, case=case.name, event_id=f"req-{len(rows)+1}")
        if candidate is not None:
            row.update(correct=correct, author=author, candidate=candidate)
        ticket = board.reserve(row)
        reply = request(model, endpoints[model], message, timeout, row)
        if reply is None:
            row["outcome"] = "provider_error"
        elif candidate is None:
            row.update(implementation(case, reply))
        else:
            row.update(review(case, candidate, correct, reply))
        board.settle(ticket, row)
        rows.append(row)
        return row

    for i, case in enumerate(cases):
        answers = {model: call(model, "implementation") for model in endpoints}
        controls = [(case.good, True), (case.bad, False)]
        if i % 2:
            controls.reverse()
        for candidate, correct in controls:
            for model in endpoints:
                call(model, "control", candidate, correct)
        for author, answer in answers.items():
            if answer["outcome"] == "passed":
                for model in endpoints:
                    if model != author:
                        call(model, "cross_review", answer["expression"], True, author)

    summary = {}
    for model in endpoints:
        own = [r for r in rows if r["model"] == model]
        summary[model] = {"total": totals(own)}
        for phase in ("implementation", "control", "cross_review"):
            summary[model][phase] = totals([r for r in own if r["phase"] == phase])
        summary[model]["by_author"] = {
            author: totals([r for r in own if r.get("author") == author])
            for author in endpoints if author != model
        }
    return {"schema": 1, "cases": [c.name for c in cases], "models": summary,
            "temperature": 0, "max_tokens": 256, "timeout": timeout, "calls": rows}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--taskcraft", default="taskcraft-cli")
    parser.add_argument("--endpoint", action="append", nargs=2, required=True,
                        metavar=("MODEL", "PORT"))
    parser.add_argument("--cases", type=int, choices=range(1, len(CASES)+1), default=len(CASES))
    parser.add_argument("--timeout", type=int, default=120)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    endpoints = {}
    for model, port in args.endpoint:
        if (len(model) > 128 or ":/" in model or model in endpoints or
                not all(re.fullmatch(r"[a-zA-Z0-9][a-zA-Z0-9:_.-]*", p)
                        for p in model.split("/"))):
            parser.error("use distinct public model IDs")
        if not re.fullmatch("[0-9]{1,5}", port) or not 1 <= int(port) <= 65535:
            parser.error("expected a local port number")
        endpoints[model] = int(port)
    if not 2 <= len(endpoints) <= 4 or not 1 <= args.timeout <= 1800:
        parser.error("provide 2 to 4 endpoints and timeout of 1 to 1800 seconds")

    with tempfile.TemporaryDirectory() as root:
        board = Board(args.taskcraft, Path(root), endpoints)
        report = compare(board, endpoints, CASES[:args.cases], args.timeout)
    args.output.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")


if __name__ == "__main__":
    main()
