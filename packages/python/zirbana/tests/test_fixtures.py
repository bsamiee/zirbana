"""Each fixture folder's definition, run as Python, writes its golden document alone to descriptor 0 whatever it prints, `emit` writes what a writer states and where each record of it was built, and ty passes the package and every definition and refuses a wrong declaration."""

import json
import os
import subprocess
import sys
import tomllib
from collections import UserList
from collections.abc import Callable, Iterator
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from types import MappingProxyType

import pytest

from zirbana import app, backend, bucket, container, daemon, emit, ephemeral, files, stable

ROOT = Path(__file__).resolve().parents[4]
FIXTURES = ROOT / "tests" / "fixtures"
PACKAGE = Path(__file__).resolve().parents[1]
RELEASE = tomllib.loads((ROOT / "Cargo.toml").read_text())["workspace"]["package"]["version"]
FOLDERS = sorted(folder for folder in FIXTURES.iterdir() if folder.is_dir())


def _defined(folder: Path, *, sites: bool = False) -> tuple[int, str, str, object, object]:
    """Runs `backend.py` of `folder` as the engine runs it, descriptor 0 a pipe the document reaches, and where `sites`, a second pipe `ZIRBANA_WRITTEN` names: its status, stdout, stderr, the document, and the sites, `None` where none was asked."""
    (document, printing), (placed, placing) = os.pipe(), os.pipe()
    environment = {**os.environ, "ZIRBANA_WRITTEN": str(placing)} if sites else {**os.environ}
    with subprocess.Popen((sys.executable, "backend.py"), cwd=folder, stdin=printing, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, env=environment, pass_fds=(placing,)) as run:
        os.close(printing)
        os.close(placing)
        # Both pipes and both streams are read at once: a definition blocks on whichever fills first, and macOS gives a pipe 512 bytes under load.
        with os.fdopen(placed) as written, os.fdopen(document) as printed, ThreadPoolExecutor(max_workers=2) as readers:
            mapped, stated = readers.submit(written.read), readers.submit(printed.read)
            stdout, stderr = run.communicate()
            site_text, document_text = mapped.result(), stated.result()
    return run.returncode, stdout, stderr, json.loads(document_text), json.loads(site_text) if sites else None


@pytest.fixture
def emitted() -> Iterator[Callable[[], object]]:
    """Descriptor 0 as a pipe for `emit` in this process, and a reader of the document it holds once descriptor 0 is restored."""
    (read, write), kept = os.pipe(), os.dup(0)
    os.dup2(write, 0)
    os.close(write)

    def document() -> object:
        os.dup2(kept, 0)
        with os.fdopen(read) as printed:
            return json.loads(printed.read())

    yield document
    os.dup2(kept, 0)
    os.close(kept)


def _checked(*paths: Path) -> subprocess.CompletedProcess[str]:
    return subprocess.run((sys.executable, "-m", "ty", "check", "--error-on-warning", "--output-format", "concise", *map(str, paths)), cwd=PACKAGE, capture_output=True, text=True, check=False)


@pytest.mark.parametrize("folder", FOLDERS, ids=lambda folder: folder.name)
def test_fixture_definition_prints_its_golden_document_alone(folder: Path) -> None:
    status, stdout, stderr, document, _ = _defined(folder)
    assert (status, stdout, stderr) == (0, "", ""), f"exit status, stdout, and stderr of `{folder.name}/backend.py`"
    assert document == json.loads((folder / "document.json").read_text().replace("<version>", RELEASE)), f"descriptor 0 of `{folder.name}/backend.py` as its golden document"


def test_definition_that_prints_before_it_emits_keeps_its_prints_on_stdout_and_its_document_whole(tmp_path: Path) -> None:
    (tmp_path / "backend.py").write_text('from zirbana import backend, emit\nprint("logging parts")\nprint("{")\nemit(backend("tools"))\nprint("done")\n')
    assert _defined(tmp_path) == (0, "logging parts\n{\ndone\n", "", {"schema": RELEASE, "backend": "tools"}, None), "status, the prints alone on stdout, and the document alone on descriptor 0"


def test_emit_writes_where_each_record_a_builder_returned_was_built_by_its_path_beside_the_document(tmp_path: Path) -> None:
    definition = [
        "from zirbana import backend, container, daemon, emit, ephemeral",
        'first = daemon("first", command=("first",))',
        'cache = container("cache", image="<image>", lifetime=ephemeral())',
        'emit(backend("tools", local={"containers": [cache], "daemons": [first, daemon("second", command=("second",), after=[first])]}))',
    ]
    (tmp_path / "backend.py").write_text("\n".join(definition) + "\n")
    status, _, stderr, document, sites = _defined(tmp_path, sites=True)
    assert (status, stderr, document["local"]["daemons"][1]["after"]) == (0, "", ["daemon:first"]), "status, stderr, and a document of its own"
    assert sites == [
        [[], "backend.py", 4],
        [["local", "containers", 0], "backend.py", 3],
        [["local", "daemons", 0], "backend.py", 2],
        [["local", "daemons", 1], "backend.py", 4],
    ], "each record a builder returned, by its path, at the line of the call that built it, a word and a record no builder returned holding none"


def test_package_and_every_definition_pass_ty() -> None:
    assert FOLDERS, f"a fixture folder holding `document.json` under {FIXTURES}"
    checked = _checked(PACKAGE / "python", *(folder / "backend.py" for folder in FOLDERS))
    assert checked.returncode == 0, f"{checked.stdout}{checked.stderr}"


def test_emit_prints_any_sequence_and_mapping_and_leaves_out_none_alone(emitted: Callable[[], object], capsys: pytest.CaptureFixture[str]) -> None:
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
    assert capsys.readouterr() == ("", ""), "nothing on stdout or stderr"
    assert emitted() == {
        "schema": RELEASE,
        "backend": "tools",
        "local": {
            "containers": [{"id": "container:cache", "image": "<image>", "command": [], "env": {"MODE": ""}, "keep": {"attempts": 0}}],
            "daemons": [{"id": "daemon:first", "command": ["first"], "env": {}}, {"id": "daemon:second", "command": ["second"], "after": ["daemon:first"]}],
        },
    }


def test_app_on_files_and_each_lifetime_word_print_what_a_writer_states(emitted: Callable[[], object], capsys: pytest.CaptureFixture[str]) -> None:
    source = files("dist", {"node": {"folder": "./apps/docs"}})
    emit(backend("tools", apps=[app("docs", source, needs={"files": bucket()})], local={"containers": [container("scratch", image="<image>", lifetime=ephemeral()), container("kept", image="<image>", lifetime=stable())]}))
    assert capsys.readouterr() == ("", ""), "nothing on stdout or stderr"
    assert emitted() == {
        "schema": RELEASE,
        "backend": "tools",
        "apps": [{"id": "app:docs", "source": {"files": {"folder": "dist", "from": {"node": {"folder": "./apps/docs"}}}}, "needs": {"files": {"bucket": {}}}}],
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
