#!/usr/bin/env python3
"""Run the Rust recall through its launcher, with the same arguments.

recall was a Python program at this path until it was rewritten in Rust.
Sessions that loaded the old SKILL.md still call this path, so
it stays as a shim; new instructions call ~/.claude/skills/recall/recall.
"""

import os
import sys

launcher = os.path.join(os.path.dirname(os.path.dirname(os.path.realpath(__file__))), "recall")
os.execv(launcher, [launcher, *sys.argv[1:]])
