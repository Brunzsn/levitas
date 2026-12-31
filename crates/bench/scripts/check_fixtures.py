#!/usr/bin/env python3
"""Check every checked-in .lv benchmark/fixture with the static checker.

Setup (from the repository root):

    cargo build -p levitas-cli -p levitas-plugin-fixture
    python crates/bench/scripts/check_fixtures.py

The dynamic plugin fixture is staged in the documented checker root
`target/lv-check-root/src/` so the `lang_plugin` fixtures resolve
`lvtestplugin` without relying on a globally installed artifact.
`bench.host` is part of the checker catalog and needs no staging.
"""

import os
import shutil
import subprocess
import sys
from pathlib import Path

REPO = Path(__file__).resolve().parents[3]
IS_WINDOWS = os.name == "nt"
LV = REPO / "target" / "debug" / ("lv.exe" if IS_WINDOWS else "lv")
PLUGIN_ARTIFACT = REPO / "target" / "debug" / (
    "lvtestplugin.dll"
    if IS_WINDOWS
    else ("liblvtestplugin.so" if sys.platform.startswith("linux") else "liblvtestplugin.dylib")
)
PLUGIN_ROOT = REPO / "target" / "lv-check-root"
PROJECT_ROOT = "crates/bench/fixtures/project"


def fixture_files():
    files = []
    for base in ("crates/bench/fixtures", "lang-bench"):
        files.extend((REPO / base).rglob("*.lv"))
    return sorted(p.relative_to(REPO).as_posix() for p in files)


def root_for(rel):
    if rel.startswith("crates/bench/fixtures/project/"):
        return PROJECT_ROOT
    if rel.startswith("crates/bench/fixtures/scripts/lang_modules/") or rel == (
        "crates/bench/fixtures/scripts/lang_isolate/spawn_module_function.lv"
    ):
        return PROJECT_ROOT
    if rel.startswith("crates/bench/fixtures/scripts/lang_plugin/"):
        return str(PLUGIN_ROOT)
    return None


def main():
    if not LV.is_file():
        print(f"missing {LV}; run: cargo build -p levitas-cli -p levitas-plugin-fixture")
        return 2
    if not PLUGIN_ARTIFACT.is_file():
        print(f"missing {PLUGIN_ARTIFACT}; run: cargo build -p levitas-plugin-fixture")
        return 2

    src = PLUGIN_ROOT / "src"
    src.mkdir(parents=True, exist_ok=True)
    shutil.copy2(PLUGIN_ARTIFACT, src / PLUGIN_ARTIFACT.name)

    files = fixture_files()
    failed = []
    for rel in files:
        cmd = [str(LV), "check"]
        root = root_for(rel)
        if root:
            cmd.extend(["--root", root])
        cmd.append(rel)
        proc = subprocess.run(cmd, cwd=REPO, capture_output=True, text=True)
        if proc.returncode != 0:
            failed.append((rel, (proc.stdout + proc.stderr).strip()))
    print(f"checked {len(files)} fixture scripts: {len(files) - len(failed)} passed, {len(failed)} failed")
    for rel, output in failed:
        print(f"FAIL {rel}")
        print(output)
    return 1 if failed else 0


if __name__ == "__main__":
    raise SystemExit(main())
