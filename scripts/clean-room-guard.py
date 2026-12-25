#!/usr/bin/env python3
# Copyright 2026 Ronny Trommer <ronny@no42.org>
# SPDX-License-Identifier: Apache-2.0
"""Claude Code PreToolUse hook that enforces the clean-room rule.

Reads one tool call as JSON on stdin. Denies it when it reaches the
OpenNMS server source: the `opennms` repository of any owner on GitHub,
or a local git checkout whose remote is such a repository. Every other
call passes without output.

It catches accidents. A determined caller can get around it, so the rule
in CONTRIBUTING.md stays the authority.
"""

import json
import os
import re
import shlex
import subprocess
import sys

REASON = (
    "Clean-room rule (CONTRIBUTING.md): this call reaches OpenNMS server source. "
    "Work from the published OpenAPI document, the project's design notes, "
    "or a running Horizon instance."
)

# A repository named `opennms`, whoever owns it, so forks count.
SLUG = r"[\w.-]+/opennms(?:\.git)?(?![\w.-])"
REMOTE_SOURCE = re.compile(
    rf"(?:github\.com|githubusercontent\.com)[/:](?:repos/)?{SLUG}|\bgh\b.*{SLUG}",
    re.IGNORECASE | re.DOTALL,
)
SOURCE_REMOTE_URL = re.compile(r"[/:]opennms(?:\.git)?/?$", re.IGNORECASE)


def is_source_checkout(path, cwd, seen):
    """True when `path` lies in a git checkout of the server source."""
    path = os.path.join(cwd, os.path.expanduser(path))
    while not os.path.isdir(path):
        parent = os.path.dirname(path)
        if parent == path:
            return False
        path = parent
    if path not in seen:
        try:
            urls = subprocess.run(
                ["git", "-C", path, "config", "--get-regexp", r"^remote\..*\.url$"],
                capture_output=True, text=True, timeout=5,
            ).stdout.split()[1::2]
        except (OSError, subprocess.TimeoutExpired):
            urls = []
        seen[path] = any(SOURCE_REMOTE_URL.search(url) for url in urls)
    return seen[path]


def paths_in(tool, tool_input):
    """The file system locations a tool call names."""
    if tool == "Bash":
        command = tool_input.get("command", "")
        try:
            words = shlex.split(command)
        except ValueError:
            words = command.split()
        # The working directory is checked by the caller.
        return [w for w in words if "/" in w or w.startswith("~")]
    return [tool_input[key] for key in ("file_path", "path") if tool_input.get(key)]


def main():
    call = json.load(sys.stdin)
    tool_input = call.get("tool_input") or {}
    cwd = call.get("cwd") or os.getcwd()
    seen = {}
    denied = REMOTE_SOURCE.search(json.dumps(tool_input)) or any(
        is_source_checkout(path, cwd, seen)
        for path in [cwd, *paths_in(call.get("tool_name"), tool_input)]
    )
    if denied:
        json.dump(
            {
                "hookSpecificOutput": {
                    "hookEventName": "PreToolUse",
                    "permissionDecision": "deny",
                    "permissionDecisionReason": REASON,
                }
            },
            sys.stdout,
        )


if __name__ == "__main__":
    main()
