"""Multi-PR board and independent MCP readers. Uses rustc to replace gh, no network or account."""
import argparse
import json
import os
import shutil
import subprocess
import tempfile
import time
from pathlib import Path

from board_fixture import local_board
from probe_team_load import DEFAULT_EXE, P, PROJECT, create, team
from probe_ui import post_json


def install_gh(root):
    # An actual executable is required for Command::new("gh") on Windows.
    source = root / "fixture.rs"
    source.write_text(r'''
use std::{env,fs,process};
fn main() {
    let args: Vec<_> = env::args().skip(1).collect();
    assert_eq!(args.len(), 7);
    assert!(args[0] == "pr" && args[1] == "view" && args[3] == "--json" && args[5] == "--jq");
    assert!(args[4].contains("headRefOid") && args[6].contains(".headRefOid"));
    let repo = args[2].strip_prefix("https://github.com/example/").unwrap()
        .strip_suffix("/pull/42").unwrap();
    assert!(matches!(repo, "api" | "web" | "docs"));
    let root = env::current_exe().unwrap().parent().unwrap().to_path_buf();
    let file = root.join(format!("{repo}.json"));
    let content = fs::read_to_string(file).unwrap();
    if content.is_empty() { process::exit(2); }
    println!("{content}");
}
''', encoding="utf-8")
    gh = root / ("gh.exe" if os.name == "nt" else "gh")
    subprocess.run(["rustc", "--edition=2024", source, "-o", gh], cwd=root, check=True, timeout=60)
    assert Path(shutil.which("gh", path=str(root))).samefile(gh)


def run(exe, real_interval):
    with tempfile.TemporaryDirectory(prefix="taskcraft-links-") as folder:
        root = Path(folder)
        install_gh(root)
        with team(exe, root) as (a, b, c, cli):
            task = create(a)
            ref = dict(P, id=task)

            def status(repo, state, head="a", ci="PASSED"):
                row = dict(state=state, draft=False, review="APPROVED", ci=ci, head=head * 40)
                (root / (repo + ".json")).write_text(json.dumps(row) if state else "", encoding="utf-8")

            def read():
                return b.call_tool("task_get", ref)

            def wait(check, seconds=15):
                until = time.monotonic() + seconds
                while time.monotonic() < until:
                    watch = read()["pr_watch"]
                    links = [watch, *watch.get("additional", [])]
                    if all(not w["claim"] and w["checked_at"] is not None for w in links) and check(links):
                        return links
                    time.sleep(.3)
                raise AssertionError("Expected observations not received")

            status("api", "MERGED")
            status("web", "OPEN")
            status("docs", None)
            with local_board(exe, root) as port:
                path = f"/api/tasks/{task}/pr-watch?project={PROJECT}"

                def edit(action, code=200, **fields):
                    actual, result, _ = post_json(port, path, dict(action=action, **fields))
                    assert actual == code, (action, actual, result)
                    return result

                def url(repo):
                    return f"https://github.com/example/{repo}/pull/42"

                first = edit("schedule", url=url("api"), minutes=1)["pr_watch"]
                edit("schedule", 409, url=url("web"), minutes=1)
                edit("add", 409, url=url("API") + "/", minutes=1)
                edit("add", 400, url=url("web"), minutes=0)
                edit("add", url=url("web"), minutes=1, relation="required")
                edit("add", url=url("docs"), minutes=1, relation="related")
                api, web, docs = wait(lambda links: len(links) == 3)
                assert api["version"] == first["version"] and api["next_at"] is None
                assert web["next_at"] and web["status"]["head"] == "a" * 40 and not web["changes"]
                assert docs["error"] and not docs["status"]
                context = json.loads(cli("task", "context", PROJECT, str(task), "--json"))["text"]
                for text in (context, c.call_tool("task_review_packet", ref)["text"],
                             c.call_tool("team_status", dict(P, brief_chars=6000))["text"]):
                    assert "Слито обязательных PR 1 из 2 · связанных 1" in text, text
                    assert "aaaaaaaaaa" in text and "ошибка чтения" in text and "github.com" not in text
                risks = c.call_tool("team_status", dict(P, risk_chars=6000))
                assert risks["counts"]["pulls"] == 0  # only the informational PR failed
                if real_interval:
                    status("web", "OPEN", head="b")
                    status("docs", "CLOSED", ci="FAILED")
                    _, changed, recovered = wait(lambda links: links[1]["changes"] and not links[2]["error"], 80)
                    assert changed["checked_at"] - web["checked_at"] >= 60
                    assert len(changed["changes"]) == 1 and changed["changes"][0]["after"]["head"] == "b" * 40
                    assert not recovered["changes"] and recovered["next_at"] is None
                    history = c.call_tool("team_status", dict(P, risk_chars=6000, risk_since=risks["as_of"]))
                    assert history["counts"]["changes"] == 1 and "новая ревизия" in history["text"]
                    assert history["counts"]["pulls"] == 0
                edit("stop", version=web["version"])
                edit("remove", 409, version=web["version"])
                warning = c.call_tool("team_status", dict(P, risk_chars=6000))
                assert warning["counts"]["pulls"] == 1 and "опрос остановлен" in warning["text"]
                assert "github.com" not in warning["text"]
                edit("remove", version=api["version"])
                task = read()
                assert task["status"] == "pending" and not task["human_accepted"]
                assert task["pr_watch"]["url"] == url("web") and task["pr_watch"]["next_at"] is None
                assert task["pr_watch"]["additional"][0]["version"] == docs["version"]
                print("Multi-PR OK: three repositories, two required, one failed poll, CLI/MCP, stale editor",
                      "+ live interval and head change" if real_interval else "")


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--exe", type=Path, default=Path(os.getenv("TASKCRAFT_TEST_EXE", DEFAULT_EXE)))
    parser.add_argument("--real-interval", action="store_true")
    args = parser.parse_args()
    run(args.exe.resolve(), args.real_interval)
