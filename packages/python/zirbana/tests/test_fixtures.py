"""The package's runner writes where each record of a definition was built beside its document, takes the one backend it holds under any name, writes any sequence and mapping, and reports a throw as Python running the file reports it, and ty passes the package and every fixture's definition and refuses a wrong declaration."""

import json
import os
import subprocess
import sys
import tomllib
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[4]
FIXTURES = ROOT / "tests" / "fixtures"
PACKAGE = Path(__file__).resolve().parents[1]
RELEASE = tomllib.loads((ROOT / "Cargo.toml").read_text())["workspace"]["package"]["version"]
FOLDERS = sorted(folder for folder in FIXTURES.iterdir() if folder.is_dir())


def _defined(folder: Path, written: Path, /) -> tuple[int, str, str, object, object]:
    """Runs `backend.py` of `folder` as the engine runs it, `python3 -m zirbana.definition backend.py` with `written` named in `ZIRBANA_OUTDIR`: its status, stdout, stderr, and the document and the sites the runner wrote there."""
    run = subprocess.run((sys.executable, "-m", "zirbana.definition", "backend.py"), cwd=folder, capture_output=True, text=True, env={**os.environ, "ZIRBANA_OUTDIR": str(written)}, check=False)
    return run.returncode, run.stdout, run.stderr, json.loads((written / "document.json").read_text()), json.loads((written / "written.json").read_text())


def _checked(*paths: Path) -> subprocess.CompletedProcess[str]:
    return subprocess.run((sys.executable, "-m", "ty", "check", "--error-on-warning", "--output-format", "concise", *map(str, paths)), cwd=PACKAGE, capture_output=True, text=True, check=False)


def test_runner_writes_where_each_record_a_builder_returned_was_built_by_its_path_beside_the_document(tmp_path: Path) -> None:
    definition = [
        "from zirbana import backend, container, daemon, ephemeral",
        'first = daemon("first", command=("first",))',
        'cache = container("cache", image="<image>", lifetime=ephemeral())',
        'tools = backend("tools", local={"containers": [cache], "daemons": [first, daemon("second", command=("second",), after=[first])]})',
    ]
    (tmp_path / "backend.py").write_text("\n".join(definition) + "\n")
    status, _, stderr, document, sites = _defined(tmp_path, tmp_path)
    assert (status, stderr, document["local"]["daemons"][1]["after"]) == (0, "", ["daemon:first"]), "status, stderr, and a document of its own"
    assert sites == [
        [[], "backend.py", 4],
        [["local", "containers", 0], "backend.py", 3],
        [["local", "daemons", 0], "backend.py", 2],
        [["local", "daemons", 1], "backend.py", 4],
    ], "each record a builder returned, by its path, at the line of the call that built it, a word and a record no builder returned holding none"


def test_runner_writes_the_one_backend_two_module_level_names_hold(tmp_path: Path) -> None:
    (tmp_path / "backend.py").write_text('from zirbana import backend\ntools = backend("tools")\nshops = tools\n')
    assert _defined(tmp_path, tmp_path)[:4] == (0, "", "", {"schema": RELEASE, "backend": "tools"}), "status, no output, and the one document"


@pytest.mark.parametrize(
    "files",
    [
        pytest.param({"backend.py": 'def broke():\n    raise RuntimeError("broke")\n\n\nbroke()\n'}, id="throw_in_a_function_of_the_definition"),
        pytest.param({"backend.py": "from part import broke\n\nbroke()\n", "part.py": 'def broke():\n    raise RuntimeError("broke")\n'}, id="throw_in_another_module"),
        pytest.param({"backend.py": "from zirbana import machines\n"}, id="import_of_a_name_the_package_lacks"),
        pytest.param({"backend.py": 'from zirbana import backend\n\ntools = backend("tools"\n'}, id="syntax_error"),
    ],
)
def test_definition_that_throws_reports_as_python_running_the_file_reports_it(files: dict[str, str], tmp_path: Path) -> None:
    for name, text in files.items():
        (tmp_path / name).write_text(text)
    commands = (("-m", "zirbana.definition", "backend.py"), ("backend.py",))
    ran, alone = [subprocess.run((sys.executable, *command), cwd=tmp_path, capture_output=True, text=True, check=False) for command in commands]
    assert (alone.returncode, ran.returncode, ran.stdout, ran.stderr) == (1, 1, alone.stdout, alone.stderr), "status of `python backend.py`, then the runner's run as it"


def test_package_and_every_definition_pass_ty() -> None:
    assert FOLDERS, f"a fixture folder holding `document.json` under {FIXTURES}"
    checked = _checked(PACKAGE / "python", *(folder / "backend.py" for folder in FOLDERS))
    assert checked.returncode == 0, f"{checked.stdout}{checked.stderr}"


def test_runner_writes_any_sequence_and_mapping_and_leaves_out_none_alone(tmp_path: Path) -> None:
    definition = [
        "from collections import UserList",
        "from types import MappingProxyType",
        "from zirbana import backend, container, daemon",
        'first = daemon("first", command=("first",), env={})',
        'keep = MappingProxyType({"attempts": 0, "restart": None})',
        'containers = UserList([container("cache", image="<image>", command=(), env=MappingProxyType({"MODE": ""}), keep=keep)])',
        'tools = backend("tools", local={"containers": containers, "daemons": UserList([first, daemon("second", command=("second",), after=UserList([first]))])})',
    ]
    (tmp_path / "backend.py").write_text("\n".join(definition) + "\n")
    assert _defined(tmp_path, tmp_path)[:4] == (
        0,
        "",
        "",
        {
            "schema": RELEASE,
            "backend": "tools",
            "local": {
                "containers": [{"id": "container:cache", "image": "<image>", "command": [], "env": {"MODE": ""}, "keep": {"attempts": 0}}],
                "daemons": [{"id": "daemon:first", "command": ["first"], "env": {}}, {"id": "daemon:second", "command": ["second"], "after": ["daemon:first"]}],
            },
        },
    ), "status, nothing on stdout or stderr, and the document"


def test_app_on_files_and_each_lifetime_word_write_what_a_writer_states(tmp_path: Path) -> None:
    definition = [
        "from zirbana import app, backend, bucket, container, ephemeral, files, stable",
        'source = files("dist", {"node": {"folder": "./apps/docs"}})',
        'scratch, kept = container("scratch", image="<image>", lifetime=ephemeral()), container("kept", image="<image>", lifetime=stable())',
        'tools = backend("tools", apps=[app("docs", source, needs={"files": bucket()})], local={"containers": [scratch, kept]})',
    ]
    (tmp_path / "backend.py").write_text("\n".join(definition) + "\n")
    assert _defined(tmp_path, tmp_path)[:4] == (
        0,
        "",
        "",
        {
            "schema": RELEASE,
            "backend": "tools",
            "apps": [{"id": "app:docs", "source": {"files": {"folder": "dist", "from": {"node": {"folder": "./apps/docs"}}}}, "needs": {"files": {"bucket": {}}}}],
            "local": {"containers": [{"id": "container:scratch", "image": "<image>", "lifetime": "ephemeral"}, {"id": "container:kept", "image": "<image>", "lifetime": "stable"}]},
        },
    ), "status, nothing on stdout or stderr, and the document"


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
    ],
)
def test_ty_refuses_a_declaration_the_shapes_refuse(tmp_path: Path, declaration: str, rule: str) -> None:
    (tmp_path / "backend.py").write_text(declaration)
    checked = _checked(tmp_path / "backend.py")
    refusals = [line for line in checked.stdout.splitlines() if ": error[" in line]
    rules = {(line.split(":")[1], line.split("error[")[1].split("]")[0]) for line in refusals}
    assert (checked.returncode, checked.stderr, {line for line, _ in rules}, ("2", rule) in rules) == (1, "", {"2"}, True), f"{declaration}{checked.stdout}"
