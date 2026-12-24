"""Keep the issue "Weekly site check" up to date with the answers of `Vidocq.exe test-sites`."""
import datetime
import json
import os
import re
import subprocess
import sys

TITLE = "Weekly site check"
AUTHOR = "github-actions[bot]"
STATE = re.compile(r"<!-- state (\{.*\}) -->")


def names(sites):
    return ", ".join(sites) if sites else "none"


def compare(sites, before, today):
    """Return the issue text and, when somebody should know, a comment.

    A site counts as broken when it gave wrong answers on two different days.
    """
    first_seen = before.get("suspects", {})
    known = before.get("broken", [])
    by = lambda health: [site for site in sites if site["health"] == health]
    suspects = {site["name"]: first_seen.get(site["name"], today) for site in by("broken")}
    broken = sorted(name for name, day in suspects.items() if name in known or day != today)
    # A site that gives no answer today is neither repaired nor newly broken.
    silent = {site["name"] for site in by("no_answer")}
    for name in silent & first_seen.keys():
        suspects[name] = first_seen[name]
        if name in known:
            broken = sorted([*broken, name])
    works = {site["name"] for site in by("works")}
    new = [name for name in broken if name not in known]
    repaired = [name for name in known if name in works]
    watched = sorted(name for name in suspects if name not in broken)

    lines = [f"Last test: {today}. {len(works)} of {len(sites)} sites work.", ""]
    lines += [f"## Broken ({len(broken)})", ""]
    reasons = {site["name"]: site["reason"] for site in sites}
    lines += [f"- **{name}**: {reasons[name]}" for name in broken] or ["None."]
    lines += ["", f"## Wrong answer once, will be tested again ({len(watched)})", ""]
    lines += [f"- **{name}**: {reasons[name]}" for name in watched] or ["None."]
    unclear = [site for site in by("no_answer") if site["name"] not in suspects]
    lines += [
        "",
        f"## Can't tell ({len(unclear)})",
        "",
        "These sites didn't answer GitHub's computer. They may work fine on yours.",
        "",
    ]
    lines += [f"- {site['name']}: {site['reason']}" for site in unclear] or ["None."]
    lines += ["", f"Need a key: {names([site['name'] for site in by('needs_key')])}."]
    state = {"suspects": suspects, "broken": broken}
    lines += ["", f"<!-- state {json.dumps(state)} -->"]

    news = []
    if new:
        news.append(f"Stopped working: **{names(new)}**. The check needs a repair.")
    if repaired:
        news.append(f"Working again: {names(repaired)}.")
    return "\n".join(lines), "\n\n".join(news)


def api(path, method="GET", **fields):
    command = ["gh", "api", "-X", method, f"repos/{os.environ['GITHUB_REPOSITORY']}/{path}"]
    sent = None
    if fields:
        command += ["--input", "-"]
        sent = json.dumps(fields)
    result = subprocess.run(command, input=sent, capture_output=True, text=True)
    if result.returncode:
        sys.exit(f"GitHub refused {method} {path}: {result.stderr.strip()}")
    return json.loads(result.stdout)


def main():
    with open(sys.argv[1], encoding="utf-8") as file:
        sites = json.load(file)["sites"]
    if not any(site["health"] == "works" for site in sites):
        sys.exit("No site worked at all, so the problem is this computer or its internet.")
    # Anyone can open an issue with this title, so only the bot's own one counts.
    # It changes with every test, so it is always among the last changed ones.
    issues = api("issues?state=all&per_page=100&sort=updated")
    issue = next(
        (
            item
            for item in issues
            if item["title"] == TITLE
            and item["user"]["login"] == AUTHOR
            and "pull_request" not in item
        ),
        None,
    )
    state = STATE.search(issue["body"] or "") if issue else None
    today = datetime.datetime.now(datetime.timezone.utc).date().isoformat()
    body, comment = compare(sites, json.loads(state[1]) if state else {}, today)
    if issue:
        api(f"issues/{issue['number']}", "PATCH", body=body, state="open")
    else:
        issue = api("issues", "POST", title=TITLE, body=body)
    if comment:
        api(f"issues/{issue['number']}/comments", "POST", body=comment)
    print(body)


if __name__ == "__main__":
    main()
