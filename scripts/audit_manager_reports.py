"""Measure evidence availability in a local TaskCraft project without publishing reports.

Only aggregate counts go to stdout. No task text is used as a command, URL,
Git revision or path. Optional --exe checks ordinary completed cards with the
local plan review tool in a disposable project. It never starts model clients.
"""
import argparse
import json
import os
import re
import subprocess
from collections import Counter
from pathlib import Path

from plan_review_fixture import workspace
from probe_coordination import connected

CHECK = re.compile(r"\b(?:cargo test|pytest|unittest|npm test|python(?:3)?\s[^\n]{0,80}(?:probe|test))\b", re.I)
COMMIT = re.compile(r"(?:\bcommit|\bкоммит\w*|\bsha|\brevision|\bревизи\w*)[ :=\x60*#№«.-]{1,6}([0-9a-f]{7,40})\b", re.I)
SOURCE = re.compile(r"\b(?:src|scripts|docs)/(?:[\w.+-]+/)*[\w.-]+\.(?:py|js|rs|md|html|css)\b")


def facts(path):
    if path.is_symlink() or not path.is_file() or path.stat().st_size > 32 * 1024 * 1024:
        raise ValueError("Provide a regular local tasks.json up to 32 MiB")
    snapshot = path.read_bytes()
    record = json.loads(snapshot)
    cards = [t for t in record["tasks"] if t["status"] == "completed"]
    if len({t["id"] for t in cards}) != len(cards):
        raise ValueError("Non-unique card identifiers")
    attempts = record.get("work", {}).get("assignments", {})
    result = dict(completed=len(cards), human_accepted=0, with_result=0, accepted_without_result=0,
                  with_command_mention=0, with_workflow=0, with_attempts=0)
    for t in cards:
        accepted = t.get("human_accepted", False)
        text = t.get("result", "")
        if not isinstance(accepted, bool) or not isinstance(text, str):
            raise ValueError("Unexpected result or acceptance type")
        result["human_accepted"] += accepted
        result["with_result"] += bool(text.strip())
        result["accepted_without_result"] += accepted and not text.strip()
        result["with_command_mention"] += bool(CHECK.search(text))
        result["with_workflow"] += t.get("workflow") is not None
        result["with_attempts"] += bool(attempts.get(str(t["id"])))
    return snapshot, cards, result


def git_index(repo):
    # Read a fixed revision and compare offline. Never resolve a user-written
    # abbreviation via a network, external repository or shell.
    def git(*args):
        return subprocess.check_output(
            ["git", "--no-replace-objects", "-C", str(repo), *args], timeout=20,
            env=dict(os.environ, GIT_NO_LAZY_FETCH="1", GIT_OPTIONAL_LOCKS="0"))
    head = git("rev-parse", "--verify", "HEAD").strip().decode("ascii")
    files = git("ls-tree", "-r", "--name-only", "-z", head, "--", "src", "scripts", "docs")
    commits = git("rev-list", head).decode("ascii").splitlines()
    return head, {os.fsdecode(p) for p in files.split(b"\0") if p}, commits


def references(cards, files, commits):
    paths, labels = [], []
    for t in cards:
        text = t.get("result", "")
        paths.append(set(SOURCE.findall(text.replace("\\", "/"))))
        labels.append({s.lower() for s in COMMIT.findall(text)})
    keys = set().union(*labels)
    hits = {key for key in keys if sum(h.startswith(key) for h in commits) == 1}
    return dict(with_path=sum(map(bool, paths)), with_all_paths_at_head=sum(bool(p) and p <= files for p in paths),
                with_labeled_revision=sum(map(bool, labels)), distinct_labels=len(keys),
                unique_matches_in_history=len(hits), with_matching_revision=sum(bool(k & hits) for k in labels))


def review(exe, cards):
    """Keep actual report text, type and acceptance only inside the private temporary tree."""
    plain = [t for t in cards if t.get("workflow") is None]
    counts = Counter()
    project = "reportaudit"
    with workspace() as root:
        data = root / "projects"
        with connected(exe, data) as client:
            client.call_tool("project_create", {"name": project})
            client.call_tool("task_create", dict(project=project, subject="Local review", work_type="coordination"))
            path = data / project / "tasks.json"
            template = json.loads(path.read_bytes())
            for offset in range(0, len(plain), 32):
                batch = plain[offset:offset + 32]
                base, = template["tasks"]
                record = dict(template, tasks=[base], work=dict(template["work"], parents={}), next_id=2 + len(batch))
                for i, t in enumerate(batch, 2):
                    record["tasks"].append(dict(base, id=i, status="completed", subject=f"Card {i}",
                        result=t.get("result", ""), human_accepted=t.get("human_accepted", False),
                        work_type=t.get("work_type", "general")))
                    record["work"]["parents"][str(i)] = 1
                content = json.dumps(record, ensure_ascii=False).encode()
                path.write_bytes(content)
                view = client.call_tool("task_plan_review", dict(project=project, parent=1))
                assert path.read_bytes() == content
                assert len(view["children"]) == view["total"] == view["completed"] == len(batch)
                assert view["accepted"] == sum(t.get("human_accepted", False) for t in batch)
                assert view["verified"] == 0
                for i, (row, t) in enumerate(zip(view["children"], batch), 2):
                    assert row["id"] == i and row["status"] == "completed"
                    assert row["work_type"] == t.get("work_type", "general")
                    assert row["human_accepted"] == t.get("human_accepted", False)
                    assert row["check"] == "none" and "check_source" not in row
                    assert "result" not in row
                    counts["reviewed"] += 1
                    counts["accepted"] += row["human_accepted"]
                    counts["verified"] += row["check"] == "passed"
    return dict(counts)


def main():
    if not __debug__:
        raise RuntimeError("Run without -O so validation remains enabled")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--tasks", type=Path, required=True)
    parser.add_argument("--repo", type=Path, help="Local Git repository to compare with the reported paths and labels")
    parser.add_argument("--exe", type=Path, help="Trusted local TaskCraft CLI for isolated plan review")
    args = parser.parse_args()
    snapshot, cards, result = facts(args.tasks)
    if args.repo:
        head, paths, commits = git_index(args.repo)
        result["head"] = head
        result["references"] = references(cards, paths, commits)
    if args.exe:
        exe = args.exe.resolve(strict=True)
        try:
            result["ordinary_cards"] = review(exe, cards)
        except Exception as error:
            # A local tool error may quote the input. Keep the report aggregate-only.
            raise RuntimeError(f"Local review failed ({type(error).__name__})") from None
    if args.tasks.read_bytes() != snapshot:
        raise RuntimeError("Source changed during measurement")
    print(json.dumps(result, sort_keys=True))


if __name__ == "__main__":
    main()
