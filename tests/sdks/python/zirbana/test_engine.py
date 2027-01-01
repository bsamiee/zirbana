"""Put a shell in the engine's place, under one program for each SDK."""

from collections.abc import Callable
from itertools import product
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
from typing import Final
from uuid import uuid4
import pytest

# --- [VALUES] ---------------------------------------------------------------------------

ROOT: Final = Path(__file__).resolve().parents[4]
LANGUAGES: Final = ("python", "typescript", "dotnet")
ENGINE: Final = '#!/bin/sh\ncase "$1" in --progress) exec /bin/sh invoke "$@" ;; esac\nexec /bin/sh "$@"\n'
RUN: Final = {"id": "bd29c09b-e029-4809-8da6-67044b012aba", "environment": "local"}

type Call = Callable[..., tuple[int, str, str]]

# --- [FIXTURES] -------------------------------------------------------------------------


def install(program: Path) -> None:
    """Write the shell script that stands for a packaged engine."""
    program.parent.mkdir(parents=True, exist_ok=True)
    program.write_text(ENGINE, encoding="utf-8")
    program.chmod(0o755)


@pytest.fixture(scope="session")
def python_program(tmp_path_factory: pytest.TempPathFactory) -> tuple[tuple[str, ...], dict[str, str]]:
    """Record an engine as a wheel installs it, before the package of this checkout."""
    folder = tmp_path_factory.mktemp("python")
    metadata = folder / "zirbana-0.0.0.dist-info"
    metadata.mkdir()
    (metadata / "METADATA").write_text("Name: zirbana\nVersion: 0.0.0\n", encoding="utf-8")
    (metadata / "RECORD").write_text("bin/zirbana,,\n", encoding="utf-8")
    install(folder / "bin/zirbana")
    return (sys.executable, str(Path(__file__).with_name("client.py"))), {"PYTHONPATH": os.pathsep.join((str(folder), str(ROOT / "sdks/python/zirbana/python")))}


@pytest.fixture(scope="session")
def typescript_program(tmp_path_factory: pytest.TempPathFactory) -> tuple[tuple[str, ...], dict[str, str]]:
    """Install the package as a registry has it, beside the engine of this platform."""
    folder = tmp_path_factory.mktemp("typescript")
    shutil.copytree(ROOT / "sdks/typescript/zirbana", folder / "sdk", ignore=shutil.ignore_patterns("node_modules"))
    manifest = folder / "sdk/package.json"
    manifest.write_text(json.dumps({**json.loads(manifest.read_text(encoding="utf-8")), "version": "0.0.0"}), encoding="utf-8")
    package = subprocess.check_output(("node", "-p", "`node_modules/@zirbana/cli-${process.platform}-${process.arch}`"), encoding="utf-8")
    install(folder / package.strip() / "zirbana")
    (folder / "node_modules/zirbana").symlink_to(folder / "sdk")
    program = folder / "client.mts"
    program.write_bytes((ROOT / "tests/sdks/typescript/zirbana/client.ts").read_bytes())
    return ("node", str(program)), {}


@pytest.fixture(scope="session")
def dotnet_program(client: Path) -> tuple[tuple[str, ...], dict[str, str]]:
    """Put an engine beside the built program, as its package does."""
    install(client.with_name("zirbana"))
    return ("dotnet", str(client)), {}


@pytest.fixture
def call(request: pytest.FixtureRequest, tmp_path: Path) -> Call:
    """Run an operation of a language's program in the folder of the case, and return its status and both streams."""

    def called(language: str, operation: str, *arguments: str, **environment: str) -> tuple[int, str, str]:
        command, own = request.getfixturevalue(f"{language}_program")
        given = ("engine", str(tmp_path), operation) if language == "dotnet" else (str(tmp_path), operation)
        result = subprocess.run((*command, *given, *arguments), input="typed", capture_output=True, encoding="utf-8", env={**os.environ, **own, **environment}, timeout=30, check=False)
        return result.returncode, result.stdout, result.stderr

    return called


# --- [TESTS] ----------------------------------------------------------------------------

# --- [RUNS]


@pytest.mark.parametrize("language", LANGUAGES)
def test_a_program_that_loses_its_engine_follows_the_run_from_the_last_event_it_got(call: Call, tmp_path: Path, language: str) -> None:
    """End the engine without an answer at the start of a run, at its cancellation, and behind a gap in its events, past lines no SDK reads."""
    (tmp_path / "invoke").write_text(
        r"""cat >>"$5"; echo >>"$5"
case "$5 $2" in
    "apply json") echo starting >&2; printf '\036%s\n' "$RUN" '{' "$KIND" "$STATUS" "$FIRST" >&2 ;;
    "run-follow json") printf '\036%s\n' "$RUN" "$NEXT" "$GAP" >&2 ;;
    "run-follow none") echo "$ANSWER" ;;
esac
""",
        encoding="utf-8",
    )
    after = 2**64 - 5
    at = "2026-12-26T12:00:00Z"

    def event(sequence: int, need: str) -> dict[str, object]:
        phase = {"status": "waiting", "needs": {need: "success"}, "reason": None, "retryIn": None}
        return {"kind": "runEvent", **RUN, "address": "app:shop", "attempt": 1, "at": at, "sequence": sequence, "phase": phase}

    report = {**RUN, "cursor": after + 3, "end": None, "events": [], "supersedes": None, "updatedAt": at, "status": {"state": "queued"}}
    lines = {
        "RUN": {"kind": "run", **RUN},
        "KIND": {"kind": str(uuid4()), "address": "app:shop"},
        "STATUS": {"kind": "change", "address": "app:shop", "phase": {"status": str(uuid4())}},
        "FIRST": event(1, "one\u2028two\u2029three"),
        "NEXT": event(after + 1, "machine:web"),
        "GAP": event(after + 3, "machine:db"),
        "ANSWER": {"status": "completed", "result": report},
    }
    status, output, errors = call(language, "follow", str(after), **{name: json.dumps(line, ensure_ascii=False) for name, line in lines.items()})

    assert (status, [json.loads(line) for line in output.strip().split("\n")]) == (0, [["one\u2028two\u2029three"], ["machine:web"], ["machine:db"], [after + 3]]), errors
    asked = {name: [json.loads(line) for line in (tmp_path / name).read_text(encoding="utf-8").splitlines()] for name in ("apply", "run-cancel", "run-follow")}
    assert asked == {"apply": [{}], "run-cancel": [{**RUN, "after": 1}], "run-follow": [{**RUN, "after": after}, {**RUN, "after": after + 1}]}


@pytest.mark.parametrize("answers", [pytest.param(True, id="answered"), pytest.param(False, id="unanswered")])
def test_a_cancelled_csharp_call_tells_which_run_the_engine_began(call: Call, tmp_path: Path, *, answers: bool) -> None:
    """Cancel a call as its run begins, and let the engine finish its answer or end without one."""
    (tmp_path / "invoke").write_text("""cat >/dev/null; exec 4<>stop; trap 'printf "%s" "$ANSWER"; exit 1' TERM; printf '\\036%s\\n' "$RUN" >&2; read -r line <&4""", encoding="utf-8")
    os.mkfifo(tmp_path / "stop")
    receipt = {"status": "completed", "result": {"kind": "receipt", "value": RUN}}
    status, output, errors = call("dotnet", "interrupt", RUN=json.dumps({"kind": "run", **RUN}), ANSWER=json.dumps(receipt) if answers else "")

    assert (status, json.loads(output)) == (0, {"answered": answers, **RUN}), errors


@pytest.mark.parametrize("language", LANGUAGES)
def test_an_evaluated_definition_is_the_definition_of_a_later_call(call: Call, tmp_path: Path, language: str) -> None:
    """Lose nothing of a document in the types of the language, such as a builder that a newer engine added."""
    local = {"containers": [], "daemons": [], "docker": {}, "instances": [], "overrides": [], "postgres": {}, "selfHosted": [], "volumes": []}
    document = {
        "schema": "0.0.0",
        "backend": "studio",
        "builds": {"builders": ["local", "elsewhere"]},
        "timeout": "90s",
        "apps": [],
        "environments": [],
        "hosted": [],
        "local": local,
        "registries": {"registry.lan": {"authority": "root"}},
        "secrets": {},
    }
    (tmp_path / "invoke").write_text("cat >>calls; echo >>calls; cat answer\n", encoding="utf-8")
    (tmp_path / "answer").write_text(json.dumps({"status": "completed", "result": document}), encoding="utf-8")
    status, output, errors = call(language, "config")

    assert (status, json.loads(output)["result"]["backend"]) == (0, "studio"), errors
    first, second = (json.loads(line) for line in (tmp_path / "calls").read_text(encoding="utf-8").splitlines())
    assert (first, {**second["in"]["definition"], "local": local}) == ({}, document)


@pytest.mark.parametrize("language", LANGUAGES)
def test_the_next_call_of_a_failure_is_made_as_the_engine_stated_it(call: Call, tmp_path: Path, language: str) -> None:
    """Send the name and the arguments back, with the folder that they name."""
    (tmp_path / "invoke").write_text("""cat >"$5"; case "$5" in config) echo "$REFUSED" ;; *) echo "$HELD" ;; esac\n""", encoding="utf-8")
    suggested = {"environment": "production", "in": {"directory": "/srv/shop"}}
    failure = {"message": "production is held", "class": "retry", "next": {"name": "state-inspect", "arguments": suggested}, "cancelled": False, "diagnostics": []}
    held = {"status": "completed", "result": {"environment": "production", "holders": []}}
    status, output, errors = call(language, "next", REFUSED=json.dumps({"status": "failed", "failure": failure}), HELD=json.dumps(held))

    assert (status, json.loads(output)) == (0, held), errors
    assert json.loads((tmp_path / "state-inspect").read_text(encoding="utf-8")) == suggested


def test_a_csharp_program_learns_that_it_does_not_know_the_call_a_newer_engine_suggests(call: Call, tmp_path: Path) -> None:
    """Send nothing, as the name of the call is lost."""
    (tmp_path / "invoke").write_text("""echo "$5" >>calls; cat >/dev/null; echo "$REFUSED"\n""", encoding="utf-8")
    failure = {"message": "run `zirbana state merge`", "class": "retry", "next": {"name": "state-merge", "arguments": {}}, "cancelled": False, "diagnostics": []}
    status, output, errors = call("dotnet", "next", REFUSED=json.dumps({"status": "failed", "failure": failure}))

    assert (status, json.loads(output)) == (0, {"status": "unknown"}), errors
    assert (tmp_path / "calls").read_text(encoding="utf-8").split() == ["config"]


def test_a_report_of_a_newer_engine_reaches_a_csharp_program_whole(call: Call, tmp_path: Path) -> None:
    """Read a word, a kind of progress and a shape that this version does not know, and a payload nested deeper than readers expect."""
    (tmp_path / "invoke").write_text("""cat >/dev/null; printf '\\036%s\\n' "$CHANGE" >&2; case "$5" in queue-dead) echo "$LETTERS" ;; exec) echo "$OUTPUT" ;; esac\n""", encoding="utf-8")
    payload = "[" * 100 + "]" * 100
    letter = {"id": RUN["id"], "attempt": 5, "cause": "postponed", "enqueued": "2026-12-26T12:00:00Z", "finished": "2026-12-26T12:01:00Z", "headers": {}, "payload": json.loads(payload)}
    letters = {"address": "queue:receipts", "databases": [{"database": {"instance": "main", "name": "mail"}, "result": {f"2026-12-26T12:01:00Z/{RUN['id']}": letter}}]}
    captured = {"digest": "sha256:0"}
    output = {"exitCode": 0, "signal": None, "interruption": None, "stdout": captured, "stderr": ""}
    answers = {name: json.dumps({"status": "completed", "result": result}, separators=(",", ":")) for name, result in (("LETTERS", letters), ("OUTPUT", output))}
    status, printed, errors = call("dotnet", "newer", CHANGE=json.dumps({"kind": "rehearsal", "address": "app:shop"}), **answers)

    assert (status, json.loads(printed)) == (0, {"progress": [["address"]], "cause": "postponed", "payload": payload, "captured": captured}), errors


# --- [COMMANDS]


@pytest.mark.parametrize(("language", "operation"), [*product(LANGUAGES, ("run", "start")), ("python", "start_async")])
def test_an_engine_runs_a_command_as_the_program_states_it(call: Call, tmp_path: Path, language: str, operation: str) -> None:
    """Find the packaged engine, keep what the program states, and give its own input to a started command alone."""
    report = """printf '<%s>\\n' "$(pwd -P)" "$REGION" "$MODE" "$@"; cat; echo reported >&2; exit 37"""
    answer = call(language, operation, "-c", report, "engine", "zwei Wörter", "", REGION="west", MODE="development")
    received = "" if operation == "run" else "typed"

    assert answer == (37, f"<{tmp_path.resolve()}>\n<west>\n<production>\n<zwei Wörter>\n<>\n{received}", "reported\n")


@pytest.mark.parametrize(
    ("language", "operation", "told"),
    [("python", "cancel", "cancelled stopping"), ("typescript", "cancel", "cancelled"), ("typescript", "expire", "cancelled stopping"), ("dotnet", "cancel", "cancelled stopping")],
)
def test_a_cancelled_command_lets_its_engine_finish_and_waits_for_no_descendant(call: Call, tmp_path: Path, language: str, operation: str, told: str) -> None:
    """Give an engine asked to stop the time to write its record, while a process it started still holds its output."""
    command = "exec 3>held 4<>stop; echo >&3; cat release 3>&- 4>&- & trap 'echo stopping >&2; echo applied >record; exit 1' TERM; read -r line <&4"
    held, release = tmp_path / "held", tmp_path / "release"
    for name in (held, release, tmp_path / "stop"):
        os.mkfifo(name)
    with os.fdopen(os.open(held, os.O_RDONLY | os.O_NONBLOCK), "rb", buffering=0) as pipe:
        try:
            status, output, errors = call(language, operation, "-c", command)
            assert (status, output, errors.strip()) == (1, "", told)
            assert [pipe.read(1), pipe.read(1), (tmp_path / "record").read_text(encoding="utf-8")] == [b"\n", b"", "applied\n"]
        finally:
            os.close(os.open(release, os.O_RDWR))


# --- [INSTALLATION]


@pytest.mark.parametrize(
    ("language", "command", "file", "source"),
    [
        pytest.param("python", "python3 -m zirbana.evaluation", "backend.py", "from zirbana import backend\nproject = backend('studio')\n", id="python"),
        pytest.param("typescript", "node --input-type=module --eval 'await import(process.env.ZIRBANA_EVALUATOR)'", "backend.ts", "export default { backend: 'studio' };\n", id="typescript"),
    ],
)
def test_an_engine_evaluates_a_definition_with_the_sdk_that_started_it(call: Call, tmp_path: Path, language: str, command: str, file: str, source: str) -> None:
    """Reach the evaluator from a folder without packages, past another Python that stands first on the path."""
    (tmp_path / "python3").touch(mode=0o755)
    (tmp_path / file).write_text(source, encoding="utf-8")
    status, _, errors = call(language, "run", "-c", f"exec {command} . {file}", PATH=f"{tmp_path}{os.pathsep}{os.environ['PATH']}")

    assert status == 0, errors
    assert json.loads((tmp_path / "document.json").read_bytes())["backend"] == "studio"


def test_a_program_without_an_installed_engine_runs_none_it_did_not_name(tmp_path: Path) -> None:
    """Refuse to start with another executable first on the path, and use the one that is named."""
    (tmp_path / "zirbana").symlink_to(sys.executable)
    named = tmp_path / "engine"
    named.write_text(f"#!/bin/sh\nexit {os.EX_TEMPFAIL}\n", encoding="utf-8")
    named.chmod(0o755)
    environment = {**os.environ, "PATH": f"{tmp_path}{os.pathsep}{os.environ['PATH']}", "PYTHONPATH": str(ROOT / "sdks/python/zirbana/python")}
    client = """\
import sys
from zirbana.engine import Engine

try:
    Engine()
except FileNotFoundError:
    sys.exit(Engine(executable=sys.argv[1]).run().returncode)
"""
    result = subprocess.run((sys.executable, "-S", "-c", client, named), cwd=tmp_path, env=environment, check=False)

    assert result.returncode == os.EX_TEMPFAIL
