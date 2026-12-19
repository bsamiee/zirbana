"""Runs of the definition runner over definitions written into a temporary folder."""

import json
import os
from pathlib import Path
import subprocess
import sys
import tomllib
import pytest

# --- [CONSTANTS] ------------------------------------------------------------------------

RELEASE = tomllib.loads((Path(__file__).resolve().parents[4] / "Cargo.toml").read_text())["workspace"]["package"]["version"]

# --- [OPERATIONS] -----------------------------------------------------------------------


@pytest.fixture
def folder(request: pytest.FixtureRequest, tmp_path: Path) -> Path:
    """Writes each file of the case into a temporary folder."""
    for name, text in request.param.items():
        (tmp_path / name).parent.mkdir(parents=True, exist_ok=True)
        (tmp_path / name).write_text(text)
    return tmp_path


@pytest.mark.parametrize(
    ("folder", "document", "sites"),
    [
        pytest.param(
            {
                "backend.py": (
                    "from zirbana import app, backend, container, daemon, ephemeral, files, node\n"
                    'first = daemon("first", command=("first",))\n'
                    'cache = container("cache", image="<image>", lifetime=ephemeral())\n'
                    'build = node("./apps/web")\n'
                    'web = app("web", files("dist", build))\n'
                    'tools = backend("tools", apps=[web], local={"containers": [cache], "daemons": [first, daemon("second", command=("second",), after=[first])]})\n'
                )
            },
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
            id="records_of_builders_with_the_copy_an_app_makes_of_its_source",
        ),
        pytest.param(
            {
                "backend.py": (
                    "from collections import UserList\n"
                    "from types import MappingProxyType\n"
                    "from zirbana import backend, container, daemon\n"
                    'first = daemon("first", command=("first",), env={})\n'
                    'keep = MappingProxyType({"attempts": 0, "restart": None})\n'
                    'containers = UserList([container("cache", image="<image>", command=(), env=MappingProxyType({"MODE": ""}), keep=keep)])\n'
                    'tools = backend("tools", local=MappingProxyType({"containers": containers, "daemons": UserList([first, daemon("second", command=("second",), after=UserList([first]))])}))\n'
                )
            },
            {
                "schema": RELEASE,
                "backend": "tools",
                "local": {
                    "containers": [{"id": "container:cache", "image": "<image>", "command": [], "env": {"MODE": ""}, "keep": {"attempts": 0, "restart": None}}],
                    "daemons": [{"id": "daemon:first", "command": ["first"], "env": {}}, {"id": "daemon:second", "command": ["second"], "after": ["daemon:first"]}],
                },
            },
            [[[], "backend.py", 7], [["local", "containers", 0], "backend.py", 6], [["local", "daemons", 0], "backend.py", 4], [["local", "daemons", 1], "backend.py", 7]],
            id="any_sequence_and_mapping_with_explicit_null_preserved",
        ),
        pytest.param(
            {"backend.py": 'from zirbana import app, backend, node\nweb = app(\n    "web",\n    node("."),\n    processes={"web": {"entry": ["x"]}},\n)\ntools = backend("tools", apps=[web])\n'},
            {"schema": RELEASE, "backend": "tools", "apps": [{"id": "app:web", "source": {"node": {"folder": "."}}, "processes": {"web": {"entry": ["x"]}}}]},
            [[[], "backend.py", 7], [["apps", 0], "backend.py", 2], [["apps", 0, "processes", "web"], "backend.py", 2], [["apps", 0, "source"], "backend.py", 4]],
            id="process_row_at_the_line_of_the_app_call_that_attached_it",
        ),
        pytest.param(
            {"backend.py": 'from zirbana import backend, container\ncache = eval(\'container("cache", image="<image>")\')\ntools = backend("tools", local={"containers": [cache]})\n'},
            {"schema": RELEASE, "backend": "tools", "local": {"containers": [{"id": "container:cache", "image": "<image>"}]}},
            [[[], "backend.py", 3], [["local", "containers", 0], "backend.py", 2]],
            id="builder_called_from_text_with_no_file_at_the_line_that_ran_the_text",
        ),
        pytest.param(
            {
                "backend.py": (
                    "from zirbana import app, backend, node, secret\n"
                    "token, key = secret(), secret()\n"
                    'web = app("web", node(".", env={"TOKEN": token, "KEY": key, "INLINE": secret()}), settings={"token": token, "key": key})\n'
                    'tools = backend("tools", apps=[web])\n'
                )
            },
            {
                "schema": RELEASE,
                "backend": "tools",
                "apps": [{"id": "app:web", "source": {"node": {"folder": ".", "env": {"TOKEN": "token", "KEY": "key", "INLINE": "secret"}}}, "settings": {"token": "secret", "key": "secret"}}],
            },
            [[[], "backend.py", 4], [["apps", 0], "backend.py", 3], [["apps", 0, "source"], "backend.py", 3]],
            id="each_secret_by_the_key_holding_that_call_and_an_inline_one_as_written",
        ),
        pytest.param(
            {"backend.py": 'from zirbana import backend\ntools = backend("tools")\nshops = tools\n'},
            {"schema": RELEASE, "backend": "tools"},
            [[[], "backend.py", 2]],
            id="one_backend_under_two_module_level_names",
        ),
        pytest.param(
            {"backend.py": 'from zirbana import backend\ntools = backend("tools")\n', "backend/__init__.py": "tools = None\n"},
            {"schema": RELEASE, "backend": "tools"},
            [[[], "backend.py", 2]],
            id="beside_a_package_of_its_name",
        ),
        pytest.param(
            {"backend.py": "lazy from part import tools\n", "part.py": 'from zirbana import backend\ntools = backend("tools")\n'},
            {"schema": RELEASE, "backend": "tools"},
            [[[], "part.py", 2]],
            id="through_a_lazy_import",
        ),
        pytest.param(
            {"backend.py": 'import enum, pickle\nfrom zirbana import backend\n\n\nclass Name(enum.Enum):\n    TOOLS = "tools"\n\n\ntools = backend(pickle.loads(pickle.dumps(Name.TOOLS)).value)\n'},
            {"schema": RELEASE, "backend": "tools"},
            [[[], "backend.py", 9]],
            id="as_the_module_its_classes_name",
        ),
    ],
    indirect=["folder"],
)
def test_runner_writes_the_one_backend_of_the_named_file_and_the_line_that_built_each_record(folder: Path, document: object, sites: list[object]) -> None:
    """The runner writes the one backend and the line that built each record."""
    written = folder / "written"
    written.mkdir()
    run = subprocess.run((sys.executable, "-m", "zirbana.definition", "backend.py"), cwd=folder, capture_output=True, text=True, env={**os.environ, "ZIRBANA_OUTDIR": str(written)}, check=False)
    assert (run.returncode, run.stdout, run.stderr) == (0, "", ""), "status, and no output"
    assert (json.loads((written / "document.json").read_text()), sorted(json.loads((written / "written.json").read_text()))) == (document, sites), "the document, and each record by its path"


@pytest.mark.parametrize(
    ("folder", "arguments", "printed"),
    [
        pytest.param(
            {"backend.py": 'from zirbana import backend\ntools = backend("tools")\n'},
            (),
            "no definition named: the engine starts this runner with the file it runs as its last argument\n",
            id="no_file_named",
        ),
        pytest.param(
            {"backend.py": 'print("before its refusal")\nfrom zirbana import daemon\nfirst = daemon("first", command=("first",))\n'},
            ("backend.py",),
            "before its refusal\n`backend.py` declares no backend: no module-level value is one `backend(...)` returned\n",
            id="no_backend_after_a_print_stdout_holds",
        ),
        pytest.param(
            {"backend.py": 'from zirbana import backend\ntools = backend("tools")\ntools["apps"] = [tools]\n'},
            ("backend.py",),
            "`backend.py` declares a backend JSON cannot hold: the value at `['apps'][0]` holds itself\n",
            id="backend_holding_itself",
        ),
        pytest.param(
            {"backend.py": 'from zirbana import place\ntry:\n    place({"entry": ["x"]})\nexcept TypeError as error:\n    print(error)\n'},
            ("backend.py",),
            "place(): `thing` takes container, daemon, or instance as a builder returned it, a row as a builder returned it, or postgres, bucket, cache, kv, stream, "
            "or identity uncalled, and was given {'entry': ['x']}\n`backend.py` declares no backend: no module-level value is one `backend(...)` returned\n",
            id="row_no_app_returned_refused_at_its_call",
        ),
    ],
    indirect=["folder"],
)
def test_runner_refusing_a_run_prints_what_the_definition_printed_then_its_refusal_and_writes_nothing(folder: Path, arguments: tuple[str, ...], printed: str) -> None:
    """A refused run prints what the definition printed, then its refusal, and writes nothing."""
    written = folder / "written"
    written.mkdir()
    env = {**os.environ, "ZIRBANA_OUTDIR": str(written)}
    run = subprocess.run((sys.executable, "-m", "zirbana.definition", *arguments), cwd=folder, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, env=env, check=False)
    assert (run.returncode, run.stdout, sorted(written.iterdir())) == (1, printed, []), "status, the output in order, and no file written"


@pytest.mark.parametrize(
    "folder",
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
    indirect=True,
)
def test_definition_that_throws_reports_as_python_running_the_file_reports_it(folder: Path) -> None:
    """A definition that throws reports as `python backend.py` reports it."""
    env = {**os.environ, "ZIRBANA_OUTDIR": str(folder)}
    ran, alone = (
        subprocess.run((sys.executable, *command), cwd=folder, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, env=env, check=False)
        for command in (("-m", "zirbana.definition", "backend.py"), ("backend.py",))
    )
    assert (alone.returncode, ran.returncode, ran.stdout) == (1, 1, alone.stdout), "status of `python backend.py`, then the runner's run as it"
