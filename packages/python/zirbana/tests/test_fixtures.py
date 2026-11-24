"""Each fixture folder's definition, run as Python, prints its golden document alone, `emit` prints what a writer states, and ty passes the package and every definition and refuses a wrong declaration."""

import json
import subprocess
import sys
import tomllib
from collections import UserList
from pathlib import Path
from types import MappingProxyType

import pytest

from zirbana import app, backend, container, daemon, emit, ephemeral, files, stable

ROOT = Path(__file__).resolve().parents[4]
FIXTURES = ROOT / "tests" / "fixtures"
PACKAGE = Path(__file__).resolve().parents[1]
RELEASE = tomllib.loads((ROOT / "Cargo.toml").read_text())["workspace"]["package"]["version"]
FOLDERS = sorted(folder for folder in FIXTURES.iterdir() if folder.is_dir())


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
    keep = MappingProxyType({"attempts": 0, "restart": None})
    emit(
        backend(
            "tools",
            local={
                "containers": UserList([container("cache", image="<image>", command=(), env=MappingProxyType({"MODE": ""}), keep=keep)]),
                "daemons": UserList([first, daemon("second", command=("second",), after=UserList([first]))]),
            },
        )
    )
    printed = capsys.readouterr()
    assert printed.err == "", "nothing on stderr"
    assert json.loads(printed.out) == {
        "schema": RELEASE,
        "backend": "tools",
        "local": {
            "containers": [{"id": "container:cache", "image": "<image>", "command": [], "env": {"MODE": ""}, "keep": {"attempts": 0}}],
            "daemons": [{"id": "daemon:first", "command": ["first"], "env": {}}, {"id": "daemon:second", "command": ["second"], "after": ["daemon:first"]}],
        },
    }


def test_app_on_files_and_each_lifetime_word_print_what_a_writer_states(capsys: pytest.CaptureFixture[str]) -> None:
    source = files("dist", {"node": {"folder": "./apps/docs"}})
    emit(backend("tools", apps=[app("docs", source, needs={"files": "bucket"})], local={"containers": [container("scratch", image="<image>", lifetime=ephemeral()), container("kept", image="<image>", lifetime=stable())]}))
    printed = capsys.readouterr()
    assert printed.err == "", "nothing on stderr"
    assert json.loads(printed.out) == {
        "schema": RELEASE,
        "backend": "tools",
        "apps": [{"id": "app:docs", "source": {"files": {"folder": "dist", "from": {"node": {"folder": "./apps/docs"}}}}, "needs": {"files": "bucket"}}],
        "local": {"containers": [{"id": "container:scratch", "image": "<image>", "lifetime": "ephemeral"}, {"id": "container:kept", "image": "<image>", "lifetime": "stable"}]},
    }


@pytest.mark.parametrize(
    ("declaration", "rule"),
    [
        pytest.param('from zirbana import container, daemon\nd = daemon("b", command=("x",), after=[container("a", image="img")])\n', "invalid-argument-type", id="reference_of_another_kind"),
        pytest.param('from zirbana import daemon\nd = daemon("b", command=("x",), after=["daemon:a"])\n', "invalid-argument-type", id="reference_as_text"),
        pytest.param('from zirbana import container\nc = container("a", image="img", keep={"restart": "sometimes"})\n', "invalid-argument-type", id="word_outside_its_set"),
        pytest.param('from zirbana import container\nc = container("a", "img")\n', "too-many-positional-arguments", id="keyword_by_position"),
        pytest.param('from zirbana import backend\nb = backend(backend="tools")\n', "positional-only-parameter-as-kwarg", id="positional_by_keyword"),
        pytest.param('from zirbana import container\nc = container("a", image="img", keep={"backoff": "10s"})\n', "unknown-typed-dict-constructor-key", id="key_of_no_field"),
        pytest.param('from zirbana import daemon\nd = daemon(command=("x",))\n', "missing-argument", id="required_positional_left_out"),
        pytest.param('from zirbana import container\nc = container("a")\n', "missing-argument", id="required_keyword_left_out"),
        pytest.param('from zirbana import container\nc = container("a", image="img", bogus=1)\n', "unknown-argument", id="keyword_of_no_field"),
        pytest.param('from zirbana import app\na = app("docs", {"files": {}})\n', "invalid-argument-type", id="required_key_of_a_record_left_out"),
        pytest.param('from zirbana import app\na = app("docs", {"files": {"folder": "dist", "from": "bad"}})\n', "invalid-argument-type", id="key_python_spells_not_of_the_wrong_type"),
        pytest.param('from zirbana import Container\nc: Container = {"id": "container:a", "image": "img"}\n', "invalid-argument-type", id="identity_as_text"),
        pytest.param('from zirbana import Container, DaemonId\nc: Container = {"id": DaemonId("daemon:a"), "image": "img"}\n', "invalid-argument-type", id="identity_of_another_kind"),
        pytest.param('from zirbana import container, emit\nemit(container("a", image="img"))\n', "invalid-argument-type", id="emit_of_no_document"),
        pytest.param('from zirbana import backend, emit\nemit(document=backend("tools"))\n', "positional-only-parameter-as-kwarg", id="emit_by_keyword"),
    ],
)
def test_ty_refuses_a_declaration_the_shapes_refuse(tmp_path: Path, declaration: str, rule: str) -> None:
    (tmp_path / "backend.py").write_text(declaration)
    checked = _checked(tmp_path / "backend.py")
    refusals = [line for line in checked.stdout.splitlines() if ": error[" in line]
    rules = {(line.split(":")[1], line.split("error[")[1].split("]")[0]) for line in refusals}
    assert (checked.returncode, checked.stderr, {line for line, _ in rules}, ("2", rule) in rules) == (1, "", {"2"}, True), f"{declaration}{checked.stdout}"
