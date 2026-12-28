"""Exercise the workflow scripts against local commits and synthetic CI runs."""

import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest

SCRIPTS = Path(__file__).resolve().parent


class Workflows(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        self.output = self.root / "output"
        self.git("init", "-q", "-b", "main")
        self.git("config", "user.name", "Fixture")
        self.git("config", "user.email", "test@example.invalid")
        self.write("Cargo.toml", '[package]\nversion = "1.2.3"\n')
        self.write("CHANGELOG.md", "## [1.2.3] - Today\n\nNew.\n\n## 1.2.2\nOld.\n")
        self.write("src/main.rs", "fn main() {}\n")
        self.base = self.commit()
        self.git("tag", "-a", "v1.2.3", "-m", "Release")

    def git(self, *args):
        return subprocess.check_output(["git", *args], cwd=self.root, text=True).strip()

    def write(self, name, text):
        path = self.root / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text)

    def commit(self):
        self.git("add", ".")
        self.git("commit", "-qm", "test: fixture")
        return self.git("rev-parse", "HEAD")

    def script(self, name, **env):
        self.output.write_text("")
        interpreter = "python3" if name.endswith(".py") else "bash"
        subprocess.run(
            [interpreter, SCRIPTS / name],
            cwd=self.root,
            env=dict(os.environ, GITHUB_OUTPUT=str(self.output), **env),
            check=True,
            timeout=10,
            capture_output=True,
        )
        return dict(line.split("=", 1) for line in self.output.read_text().splitlines())

    def test_docs_skip_only_with_known_base(self):
        self.write("README.md", "Hello")
        self.write("docs/usage.md", "Usage")
        self.write("assets/icon.svg", "Icon")
        self.commit()
        for base, expected in [(self.base, "false"), ("", "true"), ("0" * 40, "true")]:
            self.assertEqual(self.script("changes.sh", BASE=base)["code"], expected)
        self.git("mv", "src/main.rs", "docs/example.md")
        self.commit()
        self.assertEqual(self.script("changes.sh", BASE=self.base)["code"], "true")

    def test_markdown_embedded_in_the_binary_is_code(self):
        self.write("src/cli/templates/faq.md", "Handbook")
        self.commit()
        self.assertEqual(self.script("changes.sh", BASE=self.base)["code"], "true")

    def test_tag_selection(self):
        self.write("CHANGELOG.md", "Updated after the release")
        head = self.commit()
        for event, ref, tag in [
            ("push", "branch", "v1.2.3"),  # called from release-plz
            ("push", "tag", ""),
            ("workflow_dispatch", "branch", "v1.2.3"),
        ]:
            result = self.script(
                "version.py", GITHUB_SHA=head, INPUT_TAG=tag,
                GITHUB_EVENT_NAME=event, GITHUB_REF_TYPE=ref, GITHUB_REF_NAME="v1.2.3",
            )
            self.assertEqual(result, {"version": "1.2.3", "tag": "v1.2.3", "commit": self.base})
            self.assertEqual((self.root / "notes.md").read_text(), "New.\n")

    def test_empty_manual_input_never_releases_the_selected_tag(self):
        result = self.script(
            "version.py", INPUT_TAG="", GITHUB_SHA=self.base,
            GITHUB_EVENT_NAME="workflow_dispatch", GITHUB_REF_TYPE="tag", GITHUB_REF_NAME="v1.2.3",
        )
        self.assertEqual(result["tag"], "")
        self.assertEqual(result["commit"], self.base)
        self.assertFalse((self.root / "notes.md").exists())

    def test_wrong_version_or_missing_notes(self):
        self.git("tag", "v1.2.4")
        self.write("CHANGELOG.md", "## 1.2.30\nWrong release\n")
        self.commit()
        self.git("tag", "-f", "v1.2.3")
        for tag in ["v1.2.3", "v1.2.4", "v1.2.3\nother=value"]:
            with self.assertRaises(subprocess.CalledProcessError):
                self.script(
                    "version.py", INPUT_TAG=tag, GITHUB_SHA=self.base,
                    GITHUB_EVENT_NAME="workflow_dispatch", GITHUB_REF_TYPE="branch",
                )

    def test_only_a_successful_push_to_main_for_this_commit_counts(self):
        # Apply the real jq filter to our fixture. A wait means no matching run.
        self.write("gh", """#!/bin/bash
set -eu
[[ "$*" == "run list --workflow ci.yml --event push --branch main --commit $RELEASE_SHA "* ]]
jq -r "${!#}" run.json
""")
        self.write("sleep", "#!/bin/sh\nexit 42\n")
        for name in ("gh", "sleep"):
            (self.root / name).chmod(0o700)
        env = dict(PATH=f"{self.root}:{os.environ['PATH']}", RELEASE_SHA=self.base)
        for sha, status, conclusion, allowed in [
            (self.base, "completed", "success", True),
            ("0" * 40, "completed", "success", False),
            (self.base, "completed", "failure", False),
            (self.base, "completed", "cancelled", False),
            (self.base, "in_progress", None, False),
        ]:
            self.write("run.json", json.dumps([dict(headSha=sha, status=status, conclusion=conclusion)]))
            if allowed:
                self.script("verify-ci.sh", **env)
            else:
                with self.assertRaises(subprocess.CalledProcessError):
                    self.script("verify-ci.sh", **env)


if __name__ == "__main__":
    unittest.main()
