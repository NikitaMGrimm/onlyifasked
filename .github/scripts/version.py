"""Select the tested commit and extract its release notes before building."""

import os
from pathlib import Path
import re
import subprocess
import tomllib


def git(*args):
    return subprocess.check_output(["git", *args], text=True)


# A workflow_dispatch without a tag input is always a rehearsal, even if the
# user selected a tag in the ref picker. A workflow_call inherits its caller's
# push event on main and receives the new tag as an explicit input.
tag = os.environ["INPUT_TAG"]
if os.environ["GITHUB_EVENT_NAME"] == "push" and os.environ["GITHUB_REF_TYPE"] == "tag":
    tag = os.environ["GITHUB_REF_NAME"]
commit = os.environ["GITHUB_SHA"]
if tag:
    if not re.fullmatch(r"v\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?", tag):
        raise SystemExit("Expected a version tag such as v1.2.3")
    commit = git("rev-parse", "--verify", f"refs/tags/{tag}^{{commit}}").strip()

version = tomllib.loads(git("show", f"{commit}:Cargo.toml"))["package"]["version"]
if tag:
    if tag != f"v{version}":
        raise SystemExit(f"{tag} does not match the crate version {version}")
    changelog = git("show", f"{commit}:CHANGELOG.md")
    heading = rf"^## (?:\[{re.escape(version)}\]|{re.escape(version)}(?= |$)).*$"
    match = re.search(heading, changelog, re.MULTILINE)
    notes = re.split(r"^## ", changelog[match.end():], flags=re.MULTILINE)[0] if match else ""
    if not notes.strip():
        raise SystemExit(f"Missing changelog entry for {version}")
    Path("notes.md").write_text(notes.strip() + "\n")
else:
    version += f"-dev.{commit[:7]}"

with open(os.environ["GITHUB_OUTPUT"], "a") as output:
    print(f"version={version}", f"commit={commit}", f"tag={tag}", sep="\n", file=output)
