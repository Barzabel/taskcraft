"""Measure local HTTP response bytes and latency on an isolated workspace.

No browser, providers or real project files. Each sample opens a new loopback
connection and reads the whole body. Excludes parsing, rendering and poll delay.
"""
import argparse
import json
import math
import os
import statistics
import subprocess
import tempfile
import time
from http.client import HTTPConnection
from pathlib import Path

from board_fixture import local_board
from probe_coordination import DEFAULT_EXE


def setup(exe, root):
    data = root / "projects"
    data.mkdir()
    env = {k: os.environ[k] for k in ("SystemRoot", "SYSTEMROOT", "TEMP", "TMP") if k in os.environ}
    env.update(PATH=str(root), TASKCRAFT_LOCAL_DIR=str(root / "local"), TASKCRAFT_DATA_DIR=str(data))

    def cli(*args, text=""):
        return subprocess.run([exe, *args], input=text.encode(), cwd=root, env=env, check=True,
                              stdout=subprocess.PIPE, timeout=60).stdout

    def import_batch(first):
        labels = ["Сверить описание товара и обновить правила отображения на витрине",
                  "Пересчитать стоимость доставки при смене пункта выдачи",
                  "Проверить фильтры по цене и наличию товара на складе",
                  "Согласовать текст уведомления после оформления заказа"]
        text = "Issue key,Summary,Status\n" + "".join(
            f"SHOP-{i},{labels[i % 4]} для региона {i},Open\n" for i in range(first, first + 1000))
        args = ("task", "jira", "shop", "-", "--site", "https://jira.example.test")
        plan = json.loads(cli(*args, text=text))
        assert len(plan["rows"]) == 1000 and all(row["action"] == "create" for row in plan["rows"])
        receipt = json.loads(cli(*args, "--apply", plan["token"], text=text))
        assert receipt["applied"] and len(receipt["rows"]) == 1000

    cli("project", "create", "shop", "--primary")
    import_batch(1)
    cli("task", "update", "shop", "1", "--status", "in_progress", "--owner", "Иван",
        "--description", "Только служебная заметка для одной карточки.")
    for name, count, status in [("help", 100, "pending"), ("mobile", 250, "in_progress"),
                                *((f"archive{i}", 200, "completed") for i in range(8))]:
        cli("project", "create", name, "--separate")
        text = "".join(f"- Согласовать изменения в каталоге {name} по разделу {i}\n"
                       "    Сверить сроки и зафиксировать итоговую версию в справочнике.\n"
                       for i in range(1, count + 1))
        cli("task", "import", name, "-", "--status", status, text=text)
    return import_batch


def read(port, path):
    start = time.perf_counter_ns()
    conn = HTTPConnection("127.0.0.1", port, timeout=30)
    try:
        conn.request("GET", path, headers={"Cache-Control": "no-cache", "Accept": "application/json"})
        response = conn.getresponse()
        body = response.read()
        elapsed = (time.perf_counter_ns() - start) / 1_000_000
        assert response.status == 200, (path, response.status, body[:160])
        return body, elapsed
    finally:
        conn.close()


def measure(port, size, samples):
    overview = "/api/workspace?tasks=1"
    board = "/api/tasks?project=shop&attention=1"
    # Warm up both handlers and assert that the same information is being compared.
    projects = json.loads(read(port, overview)[0])["projects"]
    assert len(projects) == 11 and sum(len(p["tasks"]) for p in projects) == size + 1950
    assert len(json.loads(read(port, board)[0])["tasks"]) == size
    times = {"overview": [], "board": [], "both": []}
    sizes = {}
    for _ in range(samples):
        for name, path in (("overview", overview), ("board", board)):
            body, elapsed = read(port, path)
            assert sizes.setdefault(name, len(body)) == len(body)
            times[name].append(elapsed)
        times["both"].append(times["overview"][-1] + times["board"][-1])
    sizes["both"] = sizes["overview"] + sizes["board"]
    print(f"{size + 1950} tasks in 11 projects, {size} on the selected board, {samples} samples")
    for name, series in times.items():
        p95 = sorted(series)[math.ceil(.95 * samples) - 1]
        print(f"{name:8} {sizes[name]:8} bytes   median {statistics.median(series):8.2f} ms   p95 {p95:8.2f} ms")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, default=Path(os.environ.get("TASKCRAFT_TEST_EXE", DEFAULT_EXE)))
    parser.add_argument("--samples", type=int, default=24)
    args = parser.parse_args()
    if not 1 <= args.samples <= 1000:
        parser.error("--samples must be between 1 and 1000")
    binary = args.exe.resolve(strict=True)
    with tempfile.TemporaryDirectory(prefix="workspace-measure-") as directory:
        folder = Path(directory)
        add = setup(binary, folder)
        with local_board(binary, folder) as port:
            measure(port, 1000, args.samples)
            add(1001)
            measure(port, 2000, args.samples)
