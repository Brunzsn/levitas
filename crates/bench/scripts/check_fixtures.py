#!/usr/bin/env python3
"""Check every checked-in .lv benchmark/fixture with the statically typed checker.

Setup (from the repository root):

    cargo build -p levitas-bench --bin check_fixtures -p levitas-plugin-fixture
    python crates/bench/scripts/check_fixtures.py

The benchmark-side `check_fixtures` harness registers the bench-only
`bench.host` signature through `CheckOptions::native_module` (it is not part
of the compiler catalog). This script stages the dynamic plugin fixture in the
documented checker root `target/lv-check-root/src/` so `lang_plugin` scripts
resolve `lvtestplugin`, then runs that harness with `--plugin-root`.
"""

import os
import shutil
import subprocess
import sys
from pathlib import Path

REPO = Path(__file__).resolve().parents[3]
IS_WINDOWS = os.name == "nt"
CHECKER = REPO / "target" / "debug" / ("check_fixtures.exe" if IS_WINDOWS else "check_fixtures")
PLUGIN_ARTIFACT = REPO / "target" / "debug" / (
    "lvtestplugin.dll"
    if IS_WINDOWS
    else ("liblvtestplugin.so" if sys.platform.startswith("linux") else "liblvtestplugin.dylib")
)
PLUGIN_ROOT = REPO / "target" / "lv-check-root"


def main():
    if not CHECKER.is_file():
        print(
            f"missing {CHECKER}; run: cargo build -p levitas-bench --bin check_fixtures -p levitas-plugin-fixture"
        )
        return 2
    if not PLUGIN_ARTIFACT.is_file():
        print(f"missing {PLUGIN_ARTIFACT}; run: cargo build -p levitas-plugin-fixture")
        return 2

    src = PLUGIN_ROOT / "src"
    src.mkdir(parents=True, exist_ok=True)
    shutil.copy2(PLUGIN_ARTIFACT, src / PLUGIN_ARTIFACT.name)

    proc = subprocess.run(
        [str(CHECKER), "--plugin-root", str(PLUGIN_ROOT)],
        cwd=REPO,
    )
    return proc.returncode


if __name__ == "__main__":
    raise SystemExit(main())
