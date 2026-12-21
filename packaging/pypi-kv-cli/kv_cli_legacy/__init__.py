"""The `kv-cli` command from the old package name: run `kov` instead."""

import os
import shutil
import subprocess
import sys
import sysconfig

NOTE = (
    "note: kv-cli is now kov (package: kovallent). Run `kov`; "
    "the `kv-cli` name will be removed in a later release."
)


def _kov():
    name = "kov.exe" if os.name == "nt" else "kov"
    beside = os.path.join(sysconfig.get_path("scripts"), name)
    if os.path.isfile(beside):
        return beside
    return shutil.which("kov")


def main():
    print(NOTE, file=sys.stderr)
    kov = _kov()
    if kov is None:
        print("kv-cli: kov is not installed; run `pip install kovallent`.", file=sys.stderr)
        return 2
    args = [kov] + sys.argv[1:]
    if os.name == "nt":
        return subprocess.call(args)
    os.execv(kov, args)
