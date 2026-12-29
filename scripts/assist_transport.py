"""Single-request text transport embedded by TaskCraft. No project reads, plugins or retries.

Test with test_assist_transport.py. The operator authorizes an exact packet in
TaskCraft first. Credentials are environment-only and never handed to Qwen.
"""
from decimal import Decimal, ROUND_CEILING
from email.utils import format_datetime, parsedate_to_datetime
from http.server import BaseHTTPRequestHandler, HTTPServer
import json
import os
from pathlib import Path
import re
import secrets
import shutil
import subprocess
import sys
import tempfile
import time
from urllib.error import HTTPError
import urllib.request as http

API = "https://openrouter.ai/api/v1/"
PAID = "deepseek/deepseek-v4.1-flash-1214"
PAID_MODELS = (PAID, "mistralai/mistral-5-nano")
LOW_PRICES = {"prompt": 0.15, "completion": 0.45, "request": 0}
FREE = re.compile(r"~?[a-z0-9._-]+/[a-zA-Z0-9._-]+:free\Z")


class NoRedirect(http.HTTPRedirectHandler):
    def redirect_request(self, *args, **kwargs):
        return None


def verify(meta, model, route, *, low=False):
    prices = meta.get("pricing", {})
    if not (meta.get("id") == model and "text" in meta["architecture"]["output_modalities"]
            and prices.get("prompt") is not None and prices.get("completion") is not None):
        raise ValueError("unavailable")
    if route == "free" and (FREE.fullmatch(model) or model == "openrouter/free"):
        if all(Decimal(str(v)) == 0 for v in prices.values() if v is not None):
            return
    if route == "paid" and low and model in PAID_MODELS:
        params = set(meta.get("supported_parameters") or [])
        efforts = (meta.get("reasoning") or {}).get("supported_efforts") or []
        caps = {**LOW_PRICES, "input_cache_read": LOW_PRICES["prompt"]}
        if ({"response_format", "reasoning", "max_tokens"} <= params and "low" in efforts
                and all(Decimal(str(prices[k])) > 0 for k in ("prompt", "completion"))
                and all(0 <= Decimal(str(v)) * 1_000_000 <= Decimal(str(caps.get(k, 0)))
                        for k, v in prices.items() if v is not None)):
            return
        raise ValueError("price_or_route")
    if route == "paid" and model == PAID:
        limits = dict(prompt="0.0000005", completion="0.000001", input_cache_read="0.0000005")
        if all(0 <= Decimal(str(v)) <= Decimal(limits.get(k, 0))
               for k, v in prices.items() if v is not None):
            return
    raise ValueError("price_or_route")


def free_models(rows):
    """Only concrete zero-price text workers. Toolcall returns calls, never text."""
    models = {}
    for row in rows:
        try:
            model = row["id"]
            if (not FREE.fullmatch(model) or model.startswith("~") or len(model) > 120
                    or model == "scaledown/toolcall:free"):
                continue
            verify(row, model, "free")
            context = row.get("context_length")
            models[model] = dict(id=model, tools="tools" in row.get("supported_parameters", []),
                                 context=context if type(context) is int and context > 0 else None)
        except (KeyError, ValueError, TypeError, ArithmeticError, AttributeError):
            continue
    return [models[k] for k in sorted(models)]


def catalog(opener, key=None):
    endpoint = (http.Request(API + "models/user", headers={"Authorization": "Bearer " + key})
                if key else API + "models")
    with opener.open(endpoint, timeout=15) as result:
        return json.loads(result.read(8_500_000), parse_float=Decimal)["data"]


def oss_model(opener, model):
    # A worker or manager always has a concrete id. Recheck that exact variant.
    if model != PAID and not re.fullmatch(r"[a-z0-9][a-z0-9._-]*/[a-zA-Z0-9._-]+:free", model):
        raise ValueError("model")
    with opener.open(API + "model/" + model, timeout=15) as result:
        return json.loads(result.read(200_000), parse_float=Decimal)["data"]


def tune_oss(body, meta):
    """Reserve room for the visible JSON on models that spend tokens reasoning."""
    params = meta.get("supported_parameters") or []
    if "response_format" in params:
        body["response_format"] = {"type": "json_object"}
    caps = meta.get("reasoning") or {}
    allowed = caps.get("supported_efforts") or []
    if body["model"] == PAID:
        body["max_tokens"] = 4096
        if "reasoning" in params and "low" in allowed:
            body["reasoning"] = {"effort": "low"}
        return
    if "reasoning" not in params:
        return
    if caps.get("mandatory") is False:
        body["reasoning"] = {"enabled": False}
    elif caps.get("mandatory") is True:
        body["max_tokens"] = 4096
        effort = next((level for level in ("minimal", "low") if level in allowed), None)
        if effort:
            body["reasoning"] = {"effort": effort}


def payload(model, prompt, route, *, effort=None, max_tokens=None):
    if not isinstance(prompt, str) or not 1 <= len(prompt.encode()) <= 12000:
        raise ValueError("invalid input")
    paid = route == "paid"
    if effort is not None or max_tokens is not None:
        if (not paid or model not in PAID_MODELS or effort != "low"
                or type(max_tokens) is not int or max_tokens not in (1536, 3072)):
            raise ValueError("paid_options")
        return dict(model=model, messages=[dict(role="user", content=prompt)], stream=False,
                    max_tokens=max_tokens, response_format={"type": "json_object"},
                    reasoning=dict(effort="low", exclude=True),
                    provider=dict(max_price=LOW_PRICES, allow_fallbacks=False, require_parameters=True))
    if not ((paid and model == PAID) or (route == "free" and
            (FREE.fullmatch(model) or model == "openrouter/free"))):
        raise ValueError("model")
    prices = {"prompt": 0.5 if paid else 0, "completion": 1 if paid else 0, "request": 0}
    return dict(model=model, messages=[dict(role="user", content=prompt)], temperature=0,
                max_tokens=1536, stream=False, provider=dict(max_price=prices, allow_fallbacks=False))


def decode(response, requested, route):
    usage = response.get("usage") or {}
    cost = usage.get("cost")
    total = None
    if cost is not None and not isinstance(cost, bool):
        n = Decimal(str(cost)) * 1_000_000
        if n.is_finite() and 0 <= n <= 10**12:
            total = int(n.to_integral_value(rounding=ROUND_CEILING))
    actual = response.get("model", "")
    if not isinstance(actual, str) or not re.fullmatch(r"[a-zA-Z0-9._~:/-]{1,120}", actual):
        actual = ""
    if route == "free":
        matching = bool(FREE.fullmatch(actual)) and (requested == actual
            or requested == "openrouter/free" or requested.startswith("~"))
    else:
        matching = route == "paid" and actual == requested and requested in PAID_MODELS
    choice = (response.get("choices") or [{}])[0]
    message = choice.get("message") or {}
    reason = choice.get("finish_reason")
    text = message.get("content")
    good = (not response.get("error") and not message.get("tool_calls") and not message.get("function_call")
            and matching and reason == "stop" and isinstance(text, str) and text.strip()
            and len(text.encode()) <= 24000 and total is not None and (route == "paid" or total == 0))
    def tokens(key):
        n = usage.get(key)
        return n if type(n) is int and 0 <= n <= 10**9 else None
    return dict(ok=bool(good), status="ok" if good else "length" if reason == "length" else "invalid_response",
                actual=actual, text=text.strip() if good else "", cost_microusd=total,
                input_tokens=tokens("prompt_tokens"), output_tokens=tokens("completion_tokens"))


def qwen_command():
    if os.name == "nt":
        binary = shutil.which("qwen.cmd")
        entry = (Path(binary).resolve().parent / "node_modules/@qwen-code/qwen-code/cli-entry.js") if binary else None
        node = shutil.which("node.exe")
        if not (entry and entry.is_file() and node):
            raise ValueError("qwen_unavailable")
        return [node, str(entry)]
    exe = shutil.which("qwen")
    if not exe:
        raise ValueError("qwen_unavailable")
    return [exe]


def isolated(root, token, endpoint):
    keep = {"PATH", "SYSTEMROOT", "WINDIR", "PATHEXT", "COMSPEC", "OS", "PROGRAMFILES",
            "PROGRAMFILES(X86)", "PROCESSOR_ARCHITECTURE", "LANG"}
    env = {k: v for k, v in os.environ.items() if k.upper() in keep}
    for key in ["USERPROFILE", "HOME", "TEMP", "TMP", "TMPDIR", "APPDATA", "LOCALAPPDATA",
                "PROGRAMDATA", "XDG_CONFIG_HOME", "XDG_CACHE_HOME", "XDG_DATA_HOME"]:
        path = root / ("HOME" if key == "USERPROFILE" else key)
        path.mkdir(exist_ok=True)
        env[key] = str(path)
    env.update(QWEN_TELEMETRY_ENABLED="false", QWEN_USAGE_STATISTICS_ENABLED="false",
               NO_PROXY="127.0.0.1,localhost", CI="true", DISABLE_AUTOUPDATER="1",
               OPENAI_API_KEY=token, OPENAI_BASE_URL=endpoint)
    return env


def qwen_once(model, prompt, upstream):
    """Terminate Qwen's OpenAI stream locally. Rebuild, never forward, its request."""
    credential = secrets.token_hex(24)
    nonce = secrets.token_hex(12)
    outcome = {}
    sent = False

    class Local(BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass

        def setup(self):
            super().setup()
            self.connection.settimeout(3)

        def do_POST(self):
            nonlocal sent
            if (self.path != "/v1/chat/completions" or sent
                    or self.headers.get("Authorization") != "Bearer " + credential):
                return self.send_error(403)
            try:
                size = int(self.headers["Content-Length"])
                if not 0 < size <= 1_000_000:
                    raise ValueError()
                request = json.loads(self.rfile.read(size))
                valid = request.get("model") == model and request.get("stream") is True
                user = json.dumps([msg["content"] for msg in request["messages"] if msg["role"] == "user"])
                if not valid or nonce not in user:
                    raise ValueError()
            except (TypeError, KeyError, ValueError):
                return self.send_error(400)
            sent = True
            try:
                outcome.update(upstream())
            except Exception:
                outcome.update(ok=False, status="upstream_error")
            content = outcome.get("text") or "No result."
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.send_header("Connection", "close")
            self.end_headers()
            for delta, reason in ((dict(role="assistant", content=content), None), ({}, "stop")):
                chunk = dict(id="chatcmpl-taskcraft", object="chat.completion.chunk", model=model,
                             created=int(time.time()), choices=[dict(index=0, delta=delta, finish_reason=reason)])
                self.wfile.write(("data: " + json.dumps(chunk) + "\n\n").encode())
            self.wfile.write(b"data: [DONE]\n\n")

    class Server(HTTPServer):
        def handle_error(self, *args):
            pass

    cmd = qwen_command()
    with tempfile.TemporaryDirectory(prefix="taskcraft-text-") as scratch, Server(("127.0.0.1", 0), Local) as server:
        server.timeout = 0.1
        root = Path(scratch).resolve()
        work = root / "empty"
        work.mkdir()
        (root / "empty.json").write_text('{"mcpServers":{}}', encoding="utf-8")
        endpoint = f"http://127.0.0.1:{server.server_port}/v1"
        args = [*cmd, "--bare", "--auth-type", "openai", "--model", model,
                "--openai-base-url", endpoint, "--approval-mode", "plan", "--max-tool-calls", "0",
                "--mcp-config", str(root / "empty.json"), "--output-format", "text",
                "--prompt", "Respond to the supplied text. Request " + nonce]
        with tempfile.TemporaryFile(dir=root) as out, tempfile.TemporaryFile(dir=root) as inp:
            inp.write(prompt.encode())
            inp.seek(0)
            with subprocess.Popen(args, cwd=work, env=isolated(root, credential, endpoint),
                                  stdin=inp, stdout=out, stderr=subprocess.DEVNULL) as proc:
                stop = time.monotonic() + 85
                while proc.poll() is None and time.monotonic() < stop:
                    server.handle_request()
                    if sent:
                        try:
                            proc.wait(timeout=60)
                        except subprocess.TimeoutExpired:
                            pass
                        break
                timed_out = proc.poll() is None
                if timed_out:
                    proc.kill()
                    proc.wait(timeout=5)
                out.seek(0)
                reply = out.read(90000).decode("utf-8", errors="replace")
                if not sent:
                    return dict(ok=False, status="qwen_not_started", cost_microusd=0, qwen_echo=False, unsent=True)
                outcome["qwen_exit"] = proc.returncode
                outcome["qwen_echo"] = bool(outcome.get("text")) and (
                    outcome["text"].replace("\r\n", "\n") == reply.strip().replace("\r\n", "\n"))
                if (not outcome["qwen_echo"] or proc.returncode != 0) and outcome.get("ok"):
                    outcome.update(ok=False, status="qwen_timeout" if timed_out else "qwen_output", text="")
                return outcome


def free_limit(headers):
    """Keep only typed timing hints. Never forward provider messages or raw headers."""
    def field(name):
        values = headers.get_all(name, []) if headers else []
        return values[0].strip() if len(values) == 1 and len(values[0]) <= 64 else ""

    if field("X-Should-Retry").lower() == "false":
        return {"retryable": False}

    now_ms = (time.time_ns() + 999_999) // 1_000_000
    after = field("Retry-After")
    until = None
    if re.fullmatch(r"[0-9]+", after):
        until = now_ms + int(after) * 1000
    elif after.endswith(" GMT"):
        try:
            date = parsedate_to_datetime(after)
            if format_datetime(date, usegmt=True) == after:
                until = max(now_ms, int(date.timestamp()) * 1000)
        except (ValueError, TypeError, OverflowError, OSError):
            pass
    # OpenRouter's Reset is an absolute Unix time in milliseconds, not seconds.
    reset = field("X-RateLimit-Reset")
    reset_ms = int(reset) if re.fullmatch(r"[0-9]+", reset) else 0
    maximum = 253402300799999  # End of year 9999, representable as RFC 3339.
    hint = {}
    if until is not None and until <= maximum:
        hint.update(source="retry_after", until_ms=until)
    if now_ms < reset_ms <= maximum:
        exhausted = field("X-RateLimit-Remaining") == "0"
        if not hint or (exhausted and reset_ms > hint["until_ms"]):
            hint.update(source="reset", until_ms=reset_ms)
        if exhausted:
            hint["shared"] = True
    return {"retry": hint} if hint else {}


def run(request):
    pool = request == {"action": "oss_pool"}
    if not pool:
        model, prompt, route, client = (request[k] for k in ("model", "text", "route", "client"))
        if client not in ("http", "qwen"):
            raise ValueError("client")
        if request.get("oss") and ("reasoning_effort" in request or "max_tokens" in request):
            raise ValueError("paid_options")
        body = payload(model, prompt, route, effort=request.get("reasoning_effort"),
                       max_tokens=request.get("max_tokens"))
    key = os.environ.get("OPENROUTER_API_KEY", "")
    if not re.fullmatch(r"sk-or-[a-zA-Z0-9._-]{18,192}", key):
        return dict(ok=False, cost_microusd=0, status="missing_key", unsent=True)
    if pool or client == "qwen":
        try:
            qwen_command()
        except ValueError:
            return dict(ok=False, cost_microusd=0, status="qwen_unavailable", unsent=True)
    opener = http.build_opener(NoRedirect)
    try:
        if pool:
            rows = catalog(opener, key)
            verify(next(m for m in rows if m["id"] == PAID), PAID, "paid")
            lookup = http.Request(API + "key", headers={"Authorization": "Bearer " + key})
            with opener.open(lookup, timeout=15) as result:
                quota = json.loads(result.read(100_000))["data"]["free_model_daily_requests"]
            if type(quota["remaining"]) is not int or quota["remaining"] < 0:
                raise ValueError("quota")
            return dict(ok=True, models=free_models(rows), remaining=quota["remaining"])
        oss = request.get("oss") is True
        low = request.get("reasoning_effort") == "low"
        if oss:
            meta = oss_model(opener, model)
        else:
            rows = catalog(opener, key) if low else catalog(opener)
            meta = next(m for m in rows if m["id"] == model)
        verify(meta, model, route, low=low)
        if oss:
            tune_oss(body, meta)
    except (OSError, KeyError, StopIteration, ValueError, TypeError, ArithmeticError, AttributeError):
        return dict(ok=False, cost_microusd=0, status="catalog", unsent=True)
    def upstream():
        req = http.Request(API + "chat/completions", data=json.dumps(body).encode(), headers={
            "Content-Type": "application/json", "Authorization": "Bearer " + key})
        try:
            with opener.open(req, timeout=50) as result:
                raw = result.read(600_000)
            response = json.loads(raw, parse_float=Decimal)
            return decode(response, model, route)
        except HTTPError as error:
            with error:
                hints = free_limit(error.headers) if route == "free" and error.code == 429 else {}
                return dict(ok=False, status="http_" + str(error.code), **hints)
        except (OSError, ValueError, TypeError, IndexError, KeyError, ArithmeticError):
            return dict(ok=False, status="no_receipt")
    if client == "qwen":
        return qwen_once(model, prompt, upstream)
    return upstream()


if __name__ == "__main__":
    if "__file__" in globals():
        sys.exit("Use taskcraft-cli agent assist, then agent send --confirm with the reviewed packet.")
    try:
        result = run(json.loads(sys.stdin.buffer.read(100_000)))
    except Exception:
        result = dict(ok=False, status="transport_error")
    print(json.dumps(result, ensure_ascii=True))
