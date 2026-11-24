"""Each fixture folder's definition, run as Python, prints its golden document alone, and the package and every definition pass ty."""

import json
import subprocess
import sys
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parents[4]
FIXTURES = ROOT / "tests" / "fixtures"
PACKAGE = Path(__file__).resolve().parents[1]


def _folders() -> list[Path]:
    return sorted(folder for folder in FIXTURES.iterdir() if (folder / "backend.ts").is_file())


def test_each_fixture_definition_prints_its_golden_document_alone() -> None:
    release = tomllib.loads((ROOT / "Cargo.toml").read_text())["workspace"]["package"]["version"]
    printed = {folder.name: subprocess.run((sys.executable, "backend.py"), cwd=folder, capture_output=True, text=True, check=False) for folder in _folders()}
    got = {name: (run.returncode, run.stderr, json.loads(run.stdout or "null")) for name, run in printed.items()}
    want = {folder.name: (0, "", json.loads((folder / "document.json").read_text().replace("<version>", release))) for folder in _folders()}
    assert want, f"a fixture folder holding `backend.ts` under {FIXTURES}"
    assert got == want, "each folder: the exit status, an empty stderr, and stdout as its golden document with `<version>` the workspace's"


def test_package_and_every_definition_pass_ty() -> None:
    definitions = [str(folder / "backend.py") for folder in _folders()]
    checked = subprocess.run((sys.executable, "-m", "ty", "check", "--error-on-warning", "--output-format", "concise", str(PACKAGE / "python"), *definitions), cwd=PACKAGE, capture_output=True, text=True, check=False)
    assert (checked.returncode, checked.stdout) == (0, "All checks passed!\n"), checked.stdout
