"""Read the Git index and optionally reachable history. Never print matched text."""
import argparse
import re
import subprocess
import sys


EMAIL = re.compile(rb"(?<![\w.+-])[\w.+-]+@([\w.-]+\.[a-z]{2,})", re.I)
LOCAL = re.compile(
    rb"(?<![\w-])(?:file|vscode(?:-insiders)?):/+"
    rb"|(?<![\w])(?:[a-z]:[\\/](?!/)|[a-z]--(?:users?|home|code|work|dev)-)"
    rb"|(?<![\w.:-])/(?:home|users|volumes|mnt)/[^/\s]+/"
    rb"|(?<![\\/])\\\\[\w.-]+\\[\w$.-]+", re.I)
# Only these complete examples occur in the legacy documentation and negative tests.
EXAMPLE = re.compile(
    rb"""(?:file:[/]{3}etc/passwd|[C]:\\\\(?:cwd\\\\data|path\\\\taskcraft-cli\.exe))(?=$|['"\x60])""")
SENSITIVE = re.compile(
    rb"(?<!\w)(?:sk-|gh[pousr]_|github_pat_)[a-zA-Z0-9._-]{22,}"
    rb"|(?<![0-9])[0-9]{5,16}:[A-Za-z0-9_-]{30,}"
    rb"|-----BEGIN (?:[A-Z0-9]+ )*PRIVATE KEY-----"
    rb"|https?://[^\s/:@]+:[^\s/@]+@")
PRIVATE = re.compile(
    rb"^(?:data/|target/)|(?:^|/)(?:\.(?:codex|qwen|taskcraft|serena|playwright-mcp)/"
    rb"|\.taskcraft-workspace\.(?:lock/|json(?:\..*)?$)"
    rb"|(?:telegram|slack)-users\.json$|.*\.sqlite(?:-.*)?$"
    rb"|\.env(?:\..*)?$|(?:agents|tasks)\.json$|.*\.jsonl$)", re.I)


def git(*args):
    return subprocess.check_output(["git", "--no-replace-objects", *args])


def checks(line):
    if b"@" in line and any(m[1].lower() != b"users.noreply.github.com" and not m[1].lower().endswith(b".invalid")
                             for m in EMAIL.finditer(line)):
        yield "email"
    if LOCAL.search(line) and LOCAL.search(EXAMPLE.sub(b"", line)):
        yield "local path"
    if line.startswith(b"SQLite format 3\0"):
        yield "local data"
    if SENSITIVE.search(line):
        yield "possible credential"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--history", action="store_true", help="also read objects reachable from all refs")
    parser.add_argument("--identity", action="store_true", help="also check the next Git author and committer")
    args = parser.parse_args()
    if git("rev-parse", "--show-prefix").strip():
        parser.error("run from the repository root")
    if args.history and git("rev-parse", "--is-shallow-repository").strip() != b"false":
        parser.error("history check requires a complete clone")

    findings = 0

    def inspect(label, content):
        nonlocal findings
        for n, line in enumerate(content.splitlines(), 1):
            for reason in checks(line):
                findings += 1
                print(f"{label} line {n} ({reason})")

    if args.identity:
        for var in ("GIT_AUTHOR_IDENT", "GIT_COMMITTER_IDENT"):
            inspect(var, git("var", var))
    ids = set()
    for entry in git("ls-files", "--stage", "-z").split(b"\0"):
        if not entry:
            continue
        meta, name = entry.split(b"\t", 1)
        mode, oid, stage = meta.split()
        if stage != b"0" or mode == b"160000":
            parser.error("cannot inspect unresolved entries or submodules")
        ids.add(oid)
        inspect("index path", name)
        if PRIVATE.search(name) and name != b".env.example":
            findings += 1
            print(f"index {oid[:12].decode()} (local data)")
    if args.history:
        ids.update(git("rev-list", "--all", "--objects", "--no-object-names").splitlines())

    counts = {"commit": 0, "tag": 0, "blob": 0}
    with subprocess.Popen(["git", "--no-replace-objects", "cat-file", "--batch"],
                          stdin=subprocess.PIPE, stdout=subprocess.PIPE) as cat:
        for oid in sorted(ids):
            cat.stdin.write(oid + b"\n")
            cat.stdin.flush()
            header = cat.stdout.readline().split()
            if len(header) != 3 or header[0] != oid:
                raise RuntimeError("missing Git object")
            kind, size = header[1].decode(), int(header[2])
            body = cat.stdout.read(size)
            if len(body) != size or cat.stdout.read(1) != b"\n":
                raise RuntimeError("incomplete Git object")
            if kind in counts:
                counts[kind] += 1
                inspect(f"{kind} {oid[:12].decode()}", body)
        cat.stdin.close()
        if cat.wait():
            raise RuntimeError("could not read Git objects")
    print(f"Checked {counts}. Findings {findings}")
    return int(bool(findings))


if __name__ == "__main__":
    sys.exit(main())
