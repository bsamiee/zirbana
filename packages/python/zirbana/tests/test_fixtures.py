"""The package's runner writes where each record of a definition was built beside its document, takes the one backend the named file holds under any name, writes any sequence and mapping, and reports a throw as Python running the file reports it, and ty passes the package and every fixture's definition and refuses a wrong declaration."""

import json
import os
import shutil
import subprocess
import sys
import tomllib
from pathlib import Path
from typing import Any

import pytest

ROOT = Path(__file__).resolve().parents[4]
FIXTURES = ROOT / "tests" / "fixtures"
PACKAGE = Path(__file__).resolve().parents[1]
RELEASE = tomllib.loads((ROOT / "Cargo.toml").read_text())["workspace"]["package"]["version"]
FOLDERS = sorted(folder for folder in FIXTURES.iterdir() if (folder / "document.json").is_file())


def _defined(folder: Path, /) -> tuple[int, str, str, Any, Any]:
    """Runs `backend.py` of `folder` as the engine runs it, `python3 -m zirbana.definition backend.py` with a folder of its own named in `ZIRBANA_OUTDIR`: its status, stdout, stderr, and the document and the sites the runner wrote there."""
    written = folder / "written"
    written.mkdir()
    run = subprocess.run((sys.executable, "-m", "zirbana.definition", "backend.py"), cwd=folder, capture_output=True, text=True, env={**os.environ, "ZIRBANA_OUTDIR": str(written)}, check=False)
    return run.returncode, run.stdout, run.stderr, json.loads((written / "document.json").read_text()), json.loads((written / "written.json").read_text())


def _checked(*paths: Path) -> subprocess.CompletedProcess[str]:
    return subprocess.run((str(Path(sys.executable).with_name("ty")), "check", "--error-on-warning", "--output-format", "concise", *map(str, paths)), cwd=PACKAGE, capture_output=True, text=True, check=False)


def test_runner_writes_where_each_record_a_builder_returned_was_built_by_its_path_beside_the_document(tmp_path: Path) -> None:
    definition = [
        "from zirbana import app, backend, container, daemon, ephemeral, files, node",
        'first = daemon("first", command=("first",))',
        'cache = container("cache", image="<image>", lifetime=ephemeral())',
        'build = node("./apps/web")',
        'web = app("web", files("dist", build))',
        'tools = backend("tools", apps=[web], local={"containers": [cache], "daemons": [first, daemon("second", command=("second",), after=[first])]})',
    ]
    (tmp_path / "backend.py").write_text("\n".join(definition) + "\n")
    assert _defined(tmp_path) == (
        0,
        "",
        "",
        {
            "schema": RELEASE,
            "backend": "tools",
            "apps": [{"id": "app:web", "source": {"files": {"folder": "dist", "from": {"node": {"folder": "./apps/web"}}}}}],
            "local": {
                "containers": [{"id": "container:cache", "image": "<image>", "lifetime": "ephemeral"}],
                "daemons": [{"id": "daemon:first", "command": ["first"]}, {"id": "daemon:second", "command": ["second"], "after": ["daemon:first"]}],
            },
        },
        [
            [[], "backend.py", 6],
            [["apps", 0], "backend.py", 5],
            [["apps", 0, "source"], "backend.py", 5],
            [["apps", 0, "source", "files", "from"], "backend.py", 4],
            [["local", "containers", 0], "backend.py", 3],
            [["local", "daemons", 0], "backend.py", 2],
            [["local", "daemons", 1], "backend.py", 6],
        ],
    ), "status, no output, the document, and each record a builder returned by its path, at the line of the call that built it, an app's copy of its source included"


@pytest.mark.parametrize(
    "files",
    [
        pytest.param({"backend.py": 'from zirbana import backend\ntools = backend("tools")\nshops = tools\n'}, id="under_two_module_level_names"),
        pytest.param({"backend.py": 'from zirbana import backend\ntools = backend("tools")\n', "backend/__init__.py": "tools = None\n"}, id="beside_a_package_of_its_name"),
        pytest.param({"backend.py": "lazy from part import tools\n", "part.py": 'from zirbana import backend\ntools = backend("tools")\n'}, id="through_a_lazy_import"),
        pytest.param(
            {"backend.py": 'import enum, pickle\nfrom zirbana import backend\n\n\nclass Name(enum.Enum):\n    TOOLS = "tools"\n\n\ntools = backend(pickle.loads(pickle.dumps(Name.TOOLS)).value)\n'},
            id="as_the_module_its_classes_name",
        ),
    ],
)
def test_runner_writes_the_one_backend_the_named_file_holds(files: dict[str, str], tmp_path: Path) -> None:
    for name, text in files.items():
        (tmp_path / name).parent.mkdir(exist_ok=True)
        (tmp_path / name).write_text(text)
    assert _defined(tmp_path)[:4] == (0, "", "", {"schema": RELEASE, "backend": "tools"}), "status, no output, and the one document"


@pytest.mark.parametrize(
    "files",
    [
        pytest.param({"backend.py": 'def broke():\n    raise RuntimeError("broke")\n\n\nbroke()\n'}, id="throw_in_a_function_of_the_definition"),
        pytest.param({"backend.py": "from part import broke\n\nbroke()\n", "part.py": 'def broke():\n    raise RuntimeError("broke")\n'}, id="throw_in_another_module"),
        pytest.param({"backend.py": "from zirbana import machines\n"}, id="import_of_a_name_the_package_lacks"),
        pytest.param({"backend.py": 'from zirbana import backend\n\ntools = backend("tools"\n'}, id="syntax_error"),
        pytest.param({"backend.py": 'print("before its throw")\nraise RuntimeError("broke")\n'}, id="throw_after_a_print_stdout_holds"),
        pytest.param(
            {"backend.py": 'import sys\n\nsys.excepthook = lambda kind, error, _: print(f"hooked {kind.__name__}: {error}", file=sys.stderr)\nraise RuntimeError("broke")\n'},
            id="throw_under_a_hook_of_the_writer",
        ),
    ],
)
def test_definition_that_throws_reports_as_python_running_the_file_reports_it(files: dict[str, str], tmp_path: Path) -> None:
    for name, text in files.items():
        (tmp_path / name).write_text(text)
    # Both streams reach one pipe, as the engine starts the runner with its stdout as stderr.
    commands = (("-m", "zirbana.definition", "backend.py"), ("backend.py",))
    env = {**os.environ, "ZIRBANA_OUTDIR": str(tmp_path)}
    ran, alone = [subprocess.run((sys.executable, *command), cwd=tmp_path, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, env=env, check=False) for command in commands]
    assert (alone.returncode, ran.returncode, ran.stdout) == (1, 1, alone.stdout), "status of `python backend.py`, then the runner's run as it"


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
        'tools = backend("tools", local=MappingProxyType({"containers": containers, "daemons": UserList([first, daemon("second", command=("second",), after=UserList([first]))])}))',
    ]
    (tmp_path / "backend.py").write_text("\n".join(definition) + "\n")
    assert _defined(tmp_path) == (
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
        [[[], "backend.py", 7], [["local", "containers", 0], "backend.py", 6], [["local", "daemons", 0], "backend.py", 4], [["local", "daemons", 1], "backend.py", 7]],
    ), "status, nothing on stdout or stderr, the document, and the sites of the records each sequence and mapping holds"


REFUSED = {
    "reference_of_another_kind": 'from zirbana import container, daemon\nd = daemon("b", command=("x",), after=[container("a", image="img")])\n',
    "reference_as_text": 'from zirbana import daemon\nd = daemon("b", command=("x",), after=["daemon:a"])\n',
    "word_outside_its_set": 'from zirbana import container\nc = container("a", image="img", keep={"restart": "sometimes"})\n',
    "keyword_by_position": 'from zirbana import container\nc = container("a", "img")\n',
    "positional_by_keyword": 'from zirbana import backend\nb = backend(backend="tools")\n',
    "key_of_no_field": 'from zirbana import container\nc = container("a", image="img", keep={"backoff": "10s"})\n',
    "required_positional_left_out": 'from zirbana import daemon\nd = daemon(command=("x",))\n',
    "required_keyword_left_out": 'from zirbana import container\nc = container("a")\n',
    "keyword_of_no_field": 'from zirbana import container\nc = container("a", image="img", bogus=1)\n',
    "required_key_of_a_record_left_out": 'from zirbana import app\na = app("docs", {"files": {}})\n',
    "key_python_spells_not_of_the_wrong_type": 'from zirbana import app\na = app("docs", {"files": {"folder": "dist", "from": "bad"}})\n',
    "identity_as_text": 'from zirbana import Container\nc: Container = {"id": "container:a", "image": "img"}\n',
    "identity_of_another_kind": 'from zirbana import Container, DaemonId\nc: Container = {"id": DaemonId("daemon:a"), "image": "img"}\n',
}
"""Each declaration the shapes refuse, by what it holds wrong, on the second line of its own file."""


def test_ty_refuses_each_declaration_the_shapes_refuse_at_its_line(tmp_path: Path) -> None:
    for name, declaration in REFUSED.items():
        (tmp_path / f"{name}.py").write_text(declaration)
    checked = _checked(*(tmp_path / f"{name}.py" for name in REFUSED))
    found: dict[str, set[tuple[str, str]]] = {name: set() for name in REFUSED}
    for line in checked.stdout.splitlines():
        if ": error[" in line:
            file, at, *_ = line.split(":")
            found.setdefault(Path(file).stem, set()).add((at, line.split("error[")[1].split("]")[0]))
    # Each refusal sits on the line of its declaration, and none is of a name the package lacks, whatever a release of ty calls its rule.
    held = {name: ({at for at, _ in rules}, any(rule.startswith("unresolved-") for _, rule in rules)) for name, rules in found.items()}
    assert (checked.returncode, checked.stderr, held) == (1, "", dict.fromkeys(REFUSED, ({"2"}, False))), checked.stdout


def test_each_app_file_golden_and_the_app_code_over_it_pass_ty_and_pyright_in_strict_mode(tmp_path: Path) -> None:
    """Decision 497: each app file's golden, and app code reading one, as a project of their own, ty reading the files its `.gitignore` names and Pyright in strict mode, each `ignore` comment of the app code standing for the refusal it names."""
    goldens = sorted({*FIXTURES.glob("**/resources*.py"), FIXTURES / "portfolio" / "server.py"})
    assert len(goldens) > 1, f"each golden of an app's Python file under {FIXTURES}"
    for golden in goldens:
        (tmp_path / golden.relative_to(FIXTURES)).parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(golden, tmp_path / golden.relative_to(FIXTURES))
    (tmp_path / "pyrightconfig.json").write_text(json.dumps({"typeCheckingMode": "strict", "reportUnnecessaryTypeIgnoreComment": "error"}))
    tools = Path(sys.executable).parent
    ty = subprocess.run((str(tools / "ty"), "check", "--error-on-warning", "--no-respect-ignore-files", "--output-format", "concise", "--project", str(tmp_path)), capture_output=True, text=True, check=False)
    pyright = subprocess.run((str(tools / "pyright"), "--pythonpath", sys.executable, "--project", str(tmp_path)), capture_output=True, text=True, check=False)
    assert (ty.returncode, pyright.returncode) == (0, 0), f"{ty.stdout}{ty.stderr}{pyright.stdout}{pyright.stderr}"
