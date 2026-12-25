"""Run definitions as the engine does, beside Python's own run where it decides the outcome."""

import json
from pathlib import Path
import subprocess
import sys
from textwrap import dedent
import pytest

# --- [OPERATIONS] -----------------------------------------------------------------------


def run(project: Path, *command: str) -> tuple[int, str, str]:
    """Run Python in a project and return its status and both output streams."""
    result = subprocess.run((sys.executable, *command), cwd=project, stdin=subprocess.DEVNULL, capture_output=True, encoding="utf-8", timeout=60, check=False)
    return result.returncode, result.stdout, result.stderr


# --- [TESTS] ----------------------------------------------------------------------------


def test_a_definition_is_an_ordinary_module_of_its_project(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    """Allow lazy imports, pickling, a changed folder and any mapping or sequence, and leave no bytecode beside the source."""
    monkeypatch.delenv("PYTHONDONTWRITEBYTECODE", raising=False)
    written = tmp_path / "written"
    for folder in (written, tmp_path / "parts", tmp_path / "backend"):
        folder.mkdir()
    (tmp_path / "backend/__init__.py").write_text('raise RuntimeError("the directory shadowed backend.py")\n', encoding="utf-8")
    (tmp_path / "backend.py").write_text(
        dedent("""\
            import os
            import pickle
            from enum import Enum
            lazy from parts.studio import project
            lazy import uninstalled_optional_integration

            class Stage(Enum):
                DRAFT = "draft"

            print(pickle.loads(pickle.dumps(Stage.DRAFT)).value)
            os.chdir("parts")
            """),
        encoding="utf-8",
    )
    (tmp_path / "parts/studio.py").write_text(
        dedent("""\
            from collections import UserList
            from types import MappingProxyType
            from zirbana import backend, daemon, local

            net = daemon("net", command=("net",), env=MappingProxyType({"MODE": ""}), scope=None)
            project = backend("studio", local(net, daemon("sync", command=["sync"], after=UserList([net]))))
            """),
        encoding="utf-8",
    )
    before = set(tmp_path.rglob("*"))

    assert run(tmp_path, "-m", "zirbana.evaluation", str(written), "backend.py") == (0, "draft\n", "")
    assert set(tmp_path.rglob("*")) == before | {written / "document.json", written / "positions.json"}
    document = json.loads((written / "document.json").read_bytes())
    assert document["local"] == {"daemons": [{"id": "daemon:net", "command": ["net"], "env": {"MODE": ""}}, {"id": "daemon:sync", "command": ["sync"], "after": ["daemon:net"]}]}
    assert [["local", "daemons", 0], "parts/studio.py", 5] in json.loads((written / "positions.json").read_bytes())


@pytest.mark.parametrize("source", ["", "project = {'backend': 'studio'}\n", "from zirbana import local\nproject = local()\n"], ids=["nothing", "plain-record", "part-of-a-backend"])
def test_a_module_that_exports_no_backend_is_told_what_to_export(tmp_path: Path, source: str) -> None:
    """Refuse every value but the one `backend(...)` returns."""
    (tmp_path / "backend.py").write_text(source, encoding="utf-8")
    status, printed, refusal = run(tmp_path, "-m", "zirbana.evaluation", str(tmp_path), "backend.py")

    assert (status, printed) == (1, "")
    assert "`backend.py` must export `project`" in refusal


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
    """Keep the status, the output and the traceback of the team's own code."""
    (tmp_path / "parts.py").write_text("def publish():\n    raise RuntimeError('export failed')\n", encoding="utf-8")
    (tmp_path / "backend.py").write_text(source, encoding="utf-8")
    evaluated = run(tmp_path, "-m", "zirbana.evaluation", str(tmp_path), "backend.py")

    assert evaluated == run(tmp_path, "backend.py")
    assert evaluated[0] == status
