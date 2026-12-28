"""Read the current gh user's public PR queue, including older unresolved threads."""
import argparse
import json
import re
import subprocess
import sys


QUERY = """
query($owner:String!, $name:String!, $active:String!, $merged:String!) {
  repository(owner:$owner, name:$name) { isPrivate }
  active:search(query:$active, type:ISSUE, first:100) {
    issueCount
    nodes {
      ... on PullRequest {
        number headRefOid updatedAt mergeable reviewDecision
        reviewThreads(first:100) { totalCount nodes { isResolved isOutdated } }
        reviews(last:1) { nodes { url state commit { oid } } }
        comments(last:1) { nodes { url } }
      }
    }
  }
  merged:search(query:$merged, type:ISSUE, first:10) {
    nodes { ... on PullRequest { number mergedAt headRefOid } }
  }
}"""


def fetch(repo):
    if not re.fullmatch(r"[a-zA-Z0-9-]+/[a-zA-Z0-9_.-]+", repo):
        raise ValueError("expected owner/repository")
    owner, name = repo.split("/")
    prefix = f"repo:{repo} is:public is:pr author:@me "
    variables = dict(owner=owner, name=name, active=prefix + "is:open sort:updated-desc",
                     merged=prefix + "is:merged sort:updated-desc")
    response = subprocess.run(["gh", "api", "graphql", "--input", "-"],
                              input=json.dumps(dict(query=QUERY, variables=variables)),
                              encoding="utf-8", capture_output=True, timeout=60, check=True)
    doc = json.loads(response.stdout)
    if doc.get("errors"):
        raise ValueError("incomplete GitHub response")
    return doc["data"]


def inventory(data, limit):
    if data["repository"]["isPrivate"] is not False or limit < 1:
        raise ValueError("expected a public repository and positive limit")
    rows = data["active"]["nodes"]
    count = data["active"]["issueCount"]
    report = dict(open=count, limit=limit, below_limit=count < limit,
                  complete=(len(rows) == count), threads=0, open_threads=0,
                  conflicts=[], changes_requested=[], unknown_mergeability=[],
                  prs=[], recently_merged=data["merged"]["nodes"])
    for pr in rows:
        number = pr["number"]
        threads = pr["reviewThreads"]
        if len(threads["nodes"]) != threads["totalCount"]:
            report["complete"] = False
        pending = [t for t in threads["nodes"] if not t["isResolved"]]
        report["threads"] += threads["totalCount"]
        report["open_threads"] += len(pending)
        if pr["mergeable"] == "CONFLICTING":
            report["conflicts"].append(number)
        if pr["mergeable"] == "UNKNOWN":
            report["unknown_mergeability"].append(number)
        if pr["reviewDecision"] == "CHANGES_REQUESTED":
            report["changes_requested"].append(number)
        review = (pr["reviews"]["nodes"] or [{}])[-1]
        comment = (pr["comments"]["nodes"] or [{}])[-1]
        report["prs"].append(dict(number=number, head=pr["headRefOid"], updated=pr["updatedAt"],
            open_threads=len(pending), outdated_open=sum(t["isOutdated"] for t in pending),
            latest_review=review.get("url"), reviewed_head=(review.get("commit") or {}).get("oid"),
            latest_comment=comment.get("url")))
    return report


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("repo", help="owner/repository")
    parser.add_argument("--limit", type=int, default=20, help="strict threshold for starting a feature")
    args = parser.parse_args()
    try:
        report = inventory(fetch(args.repo), args.limit)
    except (OSError, ValueError, KeyError, TypeError, subprocess.SubprocessError):
        sys.exit("Cannot read the public queue. Check owner/repository, gh auth status and API limits.")
    print(json.dumps(report, indent=2))
    if not report["complete"]:
        sys.exit("Incomplete PR or thread list. Check additional pages before acting.")


if __name__ == "__main__":
    main()
