"""Prints the notes of the release commit HEAD: the commits since the release
before it. A feature or a fix comes with its commit's own words, which say why;
the rest is a list."""

import re
import subprocess

RELEASE = "chore: release "


def reflow(body):
    """GitHub breaks a line where the text does, so a paragraph becomes one
    line. Trailers go, and `@lane` outside code must not notify a stranger."""
    lines, code = [], False
    for line in body.splitlines():
        fence = line.startswith("```")
        if re.match(r"(co-authored-by|signed-off-by):", line, re.I):
            continue
        begins = re.match(r"\s*([-*]|\d+\.) ", line) or not line.strip()
        if code or fence or begins or not lines or lines[-1] in ("", "```"):
            lines.append(line)
        else:
            lines[-1] += " " + line.strip()
        code ^= fence
    text = "\n".join(lines).strip()
    return re.sub(r"(?<![\w`])@(?=\w)", "@<!-- -->", text)


def notes(commits):
    """`commits` are (short hash, subject, body), the newest first."""
    told, rest = {"feat": [], "fix": []}, []
    for short, subject, body in commits:
        kind = re.match(r"(feat|fix)(\([^)]*\))?!?: (.*)", subject)
        if kind:
            told[kind[1]] += [f"### {kind[3]} ({short})", ""]
            told[kind[1]] += [reflow(body), ""] if body.strip() else []
        else:
            rest.append(f"- {subject} ({short})")
    parts = [("## New", told["feat"]), ("## Fixed", told["fix"]), ("## Also", rest and rest + [""])]
    return "\n".join(line for title, lines in parts if lines for line in [title, "", *lines])


def git(*args):
    return subprocess.run(["git", *args], check=True, capture_output=True, encoding="utf-8").stdout


def main():
    if not git("log", "-1", "--format=%s").startswith(RELEASE):
        raise SystemExit("HEAD is not a release commit")
    previous = git("log", "-1", "--format=%H", f"--grep=^{RELEASE}", "HEAD^").strip()
    log = git("log", "--format=%h%x00%s%x00%b%x01", f"{previous}..HEAD^")
    commits = [tuple(entry.strip("\n").split("\0")) for entry in log.split("\1")[:-1]]
    print(notes(commits))


if __name__ == "__main__":
    main()
