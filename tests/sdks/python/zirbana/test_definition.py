"""Run definitions as the engine does and compare them with Python's own run."""

import json
from pathlib import Path
import subprocess
import sys
from textwrap import dedent
import pytest

# --- [OPERATIONS] -----------------------------------------------------------------------


def write(root: Path, files: dict[str, str]) -> set[Path]:
    """Write the files of a project and return every path in it."""
    for name, source in files.items():
        file = root / "project" / name
        file.parent.mkdir(parents=True, exist_ok=True)
        file.write_text(dedent(source), encoding="utf-8")
    return set(root.rglob("*"))


def run(root: Path, *command: str) -> tuple[int, str]:
    """Run Python in the project and return its status and everything it printed."""
    result = subprocess.run((sys.executable, "-B", *command), cwd=root / "project", stdin=subprocess.DEVNULL, capture_output=True, encoding="utf-8", timeout=15, check=False)
    return result.returncode, result.stdout + result.stderr


# --- [TESTS] ----------------------------------------------------------------------------


def test_a_definition_is_an_ordinary_module_of_its_project(tmp_path: Path) -> None:
    """Allow lazy imports, pickling, a changed folder and any mapping or sequence, and leave nothing beside the source."""
    before = write(
        tmp_path,
        {
            "backend.py": """\
                import os
                import pickle
                from enum import Enum
                lazy from parts.studio import project
                lazy import uninstalled_optional_integration

                class Stage(Enum):
                    DRAFT = "draft"

                print(pickle.loads(pickle.dumps(Stage.DRAFT)).value)
                os.chdir("parts")
                """,
            "backend/__init__.py": 'raise RuntimeError("the directory shadowed backend.py")\n',
            "parts/studio.py": """\
                from collections import UserList
                from types import MappingProxyType
                from zirbana import backend, daemon, local

                net = daemon("net", command=("net",), env=MappingProxyType({"MODE": ""}), scope=None)
                project = backend("studio", local(net, daemon("sync", command=UserList(["sync"]), after=UserList([net]))))
                """,
        },
    )
    written = tmp_path / "written"
    written.mkdir()

    assert run(tmp_path, "-m", "zirbana.evaluation", str(written), "backend.py") == (0, "draft\n")
    assert set(tmp_path.rglob("*")) == before | {written, written / "document.json", written / "positions.json"}
    document = json.loads((written / "document.json").read_bytes())
    assert document["local"] == {"daemons": [{"id": "daemon:net", "command": ["net"], "env": {"MODE": ""}}, {"id": "daemon:sync", "command": ["sync"], "after": ["daemon:net"]}]}
    positions = {".".join(map(str, path)): (file, line) for path, file, line in json.loads((written / "positions.json").read_bytes())}
    assert positions["local.daemons.0"] == (str(Path("parts") / "studio.py"), 5)


@pytest.mark.parametrize("source", ["from zirbana import daemon\njob = daemon('job', command=['collect'])\n", "project = {'backend': 'preview'}\n"], ids=["nothing", "plain-record"])
def test_a_module_that_exports_no_backend_is_refused_and_writes_nothing(tmp_path: Path, source: str) -> None:
    """Name the export the engine reads."""
    before = write(tmp_path, {"backend.py": source})
    status, printed = run(tmp_path, "-m", "zirbana.evaluation", str(tmp_path), "backend.py")

    assert (status, set(tmp_path.rglob("*"))) == (1, before)
    assert "`backend.py` must export `project`" in printed


@pytest.mark.parametrize(
    ("source", "status"),
    [
        pytest.param("from parts import publish\nprint('running export')\npublish()\n", 1, id="exception-in-an-import"),
        pytest.param("project = backend('studio'\n", 1, id="source-python-cannot-compile"),
        pytest.param("import sys\nsys.excepthook = lambda kind, error, _: print(f'reported {kind.__name__}: {error}')\nraise RuntimeError('export failed')\n", 1, id="own-exception-hook"),
        pytest.param("from zirbana import backend\nproject = backend('studio')\nprint('cancelled')\nraise SystemExit(23)\n", 23, id="own-exit-status"),
    ],
)
def test_a_failing_definition_ends_as_python_ends_it(tmp_path: Path, source: str, status: int) -> None:
    """Keep the status, the output and the traceback of the team's own code, and write nothing."""
    before = write(tmp_path, {"backend.py": source, "parts.py": "def publish():\n    raise RuntimeError('export failed')\n"})
    evaluated = run(tmp_path, "-m", "zirbana.evaluation", str(tmp_path), "backend.py")

    assert evaluated == run(tmp_path, "backend.py")
    assert (evaluated[0], set(tmp_path.rglob("*"))) == (status, before)
