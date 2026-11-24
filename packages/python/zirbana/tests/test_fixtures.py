"""Each fixture folder's definition, run as Python, prints its golden document alone, `emit` prints what a writer states, and ty passes the package and every definition and refuses a wrong declaration."""

import json
import subprocess
import sys
import tomllib
from collections import UserList
from pathlib import Path
from types import MappingProxyType

import pytest

from zirbana import backend, container, daemon, emit

ROOT = Path(__file__).resolve().parents[4]
FIXTURES = ROOT / "tests" / "fixtures"
PACKAGE = Path(__file__).resolve().parents[1]
RELEASE = tomllib.loads((ROOT / "Cargo.toml").read_text())["workspace"]["package"]["version"]
FOLDERS = sorted(folder for folder in FIXTURES.iterdir() if (folder / "document.json").is_file())


def _checked(*paths: Path) -> subprocess.CompletedProcess[str]:
    return subprocess.run((sys.executable, "-m", "ty", "check", "--error-on-warning", "--output-format", "concise", *map(str, paths)), cwd=PACKAGE, capture_output=True, text=True, check=False)


@pytest.mark.parametrize("folder", FOLDERS, ids=lambda folder: folder.name)
def test_fixture_definition_prints_its_golden_document_alone(folder: Path) -> None:
    run = subprocess.run((sys.executable, "backend.py"), cwd=folder, capture_output=True, text=True, check=False)
    assert (run.returncode, run.stderr) == (0, ""), f"exit status and stderr of `{folder.name}/backend.py`"
    assert json.loads(run.stdout) == json.loads((folder / "document.json").read_text().replace("<version>", RELEASE)), f"stdout of `{folder.name}/backend.py` as its golden document"


def test_package_and_every_definition_pass_ty() -> None:
    assert FOLDERS, f"a fixture folder holding `document.json` under {FIXTURES}"
    checked = _checked(PACKAGE / "python", *(folder / "backend.py" for folder in FOLDERS))
    assert checked.returncode == 0, f"{checked.stdout}{checked.stderr}"


def test_emit_prints_any_sequence_and_mapping_and_leaves_out_none_alone(capsys: pytest.CaptureFixture[str]) -> None:
    first = daemon("first", command=("first",), env={})
    emit(
        backend(
            "tools",
            local={
                "containers": UserList([container("cache", image="<image>", env=MappingProxyType({"MODE": ""}))]),
                "daemons": UserList([first, daemon("second", command=("second",), after=UserList([first]))]),
            },
        )
    )
    assert json.loads(capsys.readouterr().out) == {
        "schema": RELEASE,
        "backend": "tools",
        "local": {
            "containers": [{"id": "container:cache", "image": "<image>", "env": {"MODE": ""}}],
            "daemons": [{"id": "daemon:first", "command": ["first"], "env": {}}, {"id": "daemon:second", "command": ["second"], "after": ["daemon:first"]}],
        },
    }


@pytest.mark.parametrize(
    ("declaration", "rule"),
    [
        pytest.param('from zirbana import container, daemon\nd = daemon("b", command=("x",), after=[container("a", image="img")])\n', "invalid-argument-type", id="reference_of_another_kind"),
        pytest.param('from zirbana import daemon\nd = daemon("b", command=("x",), after=["daemon:a"])\n', "invalid-argument-type", id="reference_as_text"),
        pytest.param('from zirbana import container\nc = container("a", image="img", keep={"restart": "sometimes"})\n', "invalid-argument-type", id="word_outside_its_set"),
        pytest.param('from zirbana import daemon\nd = daemon("b", command=())\n', "invalid-argument-type", id="empty_list_of_at_least_one"),
        pytest.param('from zirbana import container\nc = container("a", "img")\n', "too-many-positional-arguments", id="keyword_by_position"),
        pytest.param('from zirbana import backend\nb = backend(backend="tools")\n', "positional-only-parameter-as-kwarg", id="positional_by_keyword"),
        pytest.param('from zirbana import container\nc = container("a", image="img", keep={"backoff": "10s"})\n', "unknown-typed-dict-constructor-key", id="key_of_no_field"),
    ],
)
def test_ty_refuses_a_declaration_the_shapes_refuse(tmp_path: Path, declaration: str, rule: str) -> None:
    (tmp_path / "backend.py").write_text(declaration)
    checked = _checked(tmp_path / "backend.py")
    assert (checked.returncode, f"error[{rule}]" in checked.stdout) == (1, True), f"{declaration}{checked.stdout}{checked.stderr}"
