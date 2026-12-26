"""Put a shell in the engine's place, under a program of every SDK and under Python fixtures."""

from collections.abc import Callable
from contextlib import AbstractContextManager
from functools import cache
from itertools import product
import json
import os
from pathlib import Path
import shutil
import signal
import subprocess
import sys
import pytest
from zirbana import postgres
from zirbana.engine import Engine
from zirbana.testing import fixture, FixtureError

# --- [VALUES] ---------------------------------------------------------------------------

ROOT = Path(__file__).resolve().parents[4]

ENGINE = '#!/bin/sh\ncase "$1" in --progress) exec /bin/sh invoke "$@" ;; esac\nexec /bin/sh "$@"\n'

PYTHON = """\
import asyncio
from subprocess import TimeoutExpired
import sys
from zirbana.engine import Engine

folder, operation, *arguments = sys.argv[1:]
engine = Engine(directory=folder, environment={"MODE": "production"})


async def start():
    process = await engine.start_async(*arguments)
    return await process.wait()


match operation:
    case "apply":
        from zirbana.operations import APPLY
        def change(event):
            print(event["sequence"], event["phase"]["needs"][0])
        result = asyncio.run(engine.invoke(APPLY, {"environment": "local"}, on_progress=change))
        failure = result["failure"]
        print(failure["class"], failure["partial"]["value"]["backend"])
        position = failure["diagnostics"][0]["position"]
        print(f"{position['file']}:{position['line']}")
        sys.exit()
    case "start":
        sys.exit(engine.start(*arguments).wait())
    case "start_async":
        sys.exit(asyncio.run(start()))
try:
    result = engine.run(*arguments, timeout=1 if operation == "cancel" else None)
except TimeoutExpired as late:
    sys.exit(f"cancelled {late.stderr.decode()}")
sys.stdout.buffer.write(result.stdout)
sys.stderr.buffer.write(result.stderr)
sys.exit(result.returncode)
"""

TYPESCRIPT = """\
import { once } from 'node:events';
import { Engine } from 'zirbana/engine';

const [directory, operation, ...rest] = process.argv.slice(2);
const engine = new Engine({ directory, environment: { MODE: 'production' } });
if (operation === 'apply') {
    const onProgress = event => console.log(String(event.sequence), event.phase.needs[0]);
    const { failure } = await engine.invoke('apply', { environment: 'local' }, { onProgress });
    console.log(failure.class, failure.partial.value.backend);
    const { file, line } = failure.diagnostics[0].position;
    console.log(`${file}:${line}`);
} else if (operation === 'start') {
    [process.exitCode] = await once(engine.start(rest, { stdio: 'inherit' }), 'close');
} else {
    try {
        const limits = { cancel: { signal: AbortSignal.timeout(1000) }, expire: { timeout: 1000 } };
        const { status, stdout, stderr, timedOut } = await engine.run(rest, limits[operation]);
        process.stdout.write(stdout);
        process.stderr.write(timedOut ? `cancelled ${stderr}\n` : stderr);
        process.exitCode = status;
    } catch (error) {
        if (error.name !== 'TimeoutError') throw error;
        console.error('cancelled');
        process.exitCode = 1;
    }
}
"""

DOTNET = """\
using System.Diagnostics;
using Zirbana;
using Zirbana.Operations;

Engine engine = new() { Directory = args[0], Environment = new Dictionary<string, string> { ["MODE"] = "production" } };
if (args[1] == "apply")
{
    var outcome = await engine.InvokeAsync(Requests.Apply, new() { Environment = "local" }, new Changes());
    if (outcome is OperationResultFailed<ApplyReport> { Failure: { Class: var kind, Partial: ApplyReportPartialPlan { Value: PlanLocal plan }, Diagnostics: [{ Position: Position position }] } })
    {
        Console.WriteLine($"{kind.ToString().ToLowerInvariant()} {plan.Backend}");
        Console.WriteLine($"{position.File}:{position.Line}");
    }
    return 0;
}
if (args[1] == "start")
{
    using System.Diagnostics.Process process = System.Diagnostics.Process.Start(engine.Command(args[2..]))!;
    await process.WaitForExitAsync();
    return process.ExitCode;
}

using CancellationTokenSource deadline = new(args[1] == "cancel" ? 1000 : Timeout.Infinite);
try
{
    ProcessTextOutput output = await engine.RunAsync(args[2..], deadline.Token);
    Console.Out.Write(output.StandardOutput);
    Console.Error.Write(output.StandardError);
    return output.ExitStatus.ExitCode;
}
catch (OperationCanceledException late)
{
    Console.Error.WriteLine($"cancelled {late.Message}");
    return 1;
}

sealed class Changes : IProgress<Progress>
{
    public void Report(Progress change)
    {
        if (change is ProgressRunEvent { Sequence: var sequence, Phase: PhaseWaiting wait })
            Console.WriteLine($"{sequence} {wait.Needs[0]}");
    }
}
"""

PROJECT = f"""\
<Project Sdk="Microsoft.NET.Sdk">
  <PropertyGroup><TargetFramework>net11.0</TargetFramework><OutputType>Exe</OutputType><ImplicitUsings>enable</ImplicitUsings><Nullable>enable</Nullable></PropertyGroup>
  <ItemGroup><ProjectReference Include="{ROOT}/sdks/dotnet/Zirbana.Engine/Zirbana.Engine.csproj" /></ItemGroup>
</Project>
"""

PROGRAMS = {
    "python": (
        (sys.executable, "client.py"),
        {"client.py": PYTHON, "bin/zirbana": ENGINE, "zirbana-0.0.0.dist-info/METADATA": "Name: zirbana\nVersion: 0.0.0\n", "zirbana-0.0.0.dist-info/RECORD": "bin/zirbana,,\n"},
    ),
    "typescript": (("node", "client.mts"), {"client.mts": TYPESCRIPT}),
    "dotnet": (("dotnet", "bin/Debug/net11.0/Client.dll"), {"Client.csproj": PROJECT, "Program.cs": DOTNET, "bin/Debug/net11.0/zirbana": ENGINE}),
}

# --- [FIXTURES] -------------------------------------------------------------------------


def reply(request: int, **answer: object) -> str:
    """Return the shell command that answers a request of a fixture session."""
    return f"echo '{json.dumps({'jsonrpc': '2.0', 'id': request, **answer})}'"


def scripted(folder: Path, *lines: str) -> Engine:
    """Write a shell script and return it as the engine of a folder."""
    program = folder / "engine"
    program.write_text("\n".join(("#!/bin/sh", *lines)), encoding="utf-8")
    program.chmod(0o755)
    return Engine(directory=folder, executable=program)


SETTINGS = {"HOST": "127.0.0.1", "PORT": "5432", "USER": "owner", "PASSWORD": "hush", "DATABASE": "studio", "URL": "hush", "POOL_URL": "hush", "READ_URL": "hush", "TLS": "false"}
HELD = reply(0, result="workbench")
READABLE = reply(1, result={"handle": 19, "values": SETTINGS})
UNREADABLE = reply(1, result={"handle": 19, "values": {**SETTINGS, "PORT": "0"}})
REFUSED = reply(1, error={"code": -32603, "message": "lease busy", "data": "server"})
REFUSAL = pytest.raises(FixtureError, match="lease busy", check=lambda error: (error.code, error.data) == (-32603, "server"))
LEASE = {"request": {"postgres": {}}, "instance": "shared"}
RELEASE = {"handle": 19}


@pytest.fixture(scope="module")
def call(tmp_path_factory: pytest.TempPathFactory) -> Callable[..., tuple[int, str, str]]:
    """Run an engine command through one SDK and return the status and both streams its program ends with."""

    @cache
    def built(language: str) -> Path:
        folder = tmp_path_factory.mktemp(language)
        for name, text in PROGRAMS[language][1].items():
            (folder / name).parent.mkdir(parents=True, exist_ok=True)
            (folder / name).write_text(text, encoding="utf-8")
        match language:
            case "python":
                (folder / "bin/zirbana").chmod(0o755)
            case "typescript":
                shutil.copytree(ROOT / "sdks/typescript/zirbana", folder / "sdk", ignore=shutil.ignore_patterns("node_modules"))
                manifest = folder / "sdk/package.json"
                manifest.write_text(json.dumps({**json.loads(manifest.read_text(encoding="utf-8")), "version": "0.0.0"}), encoding="utf-8")
                package = subprocess.check_output(("node", "-p", "`node_modules/@zirbana/cli-${process.platform}-${process.arch}`"), encoding="utf-8")
                engine = folder / package.strip() / "zirbana"
                engine.parent.mkdir(parents=True)
                engine.write_text(ENGINE, encoding="utf-8")
                engine.chmod(0o755)
                (folder / "node_modules/zirbana").symlink_to(folder / "sdk")
            case _:
                subprocess.run(
                    ("dotnet", "build", "--nologo", "--disable-build-servers", "-warnaserror", folder), check=True, env={**os.environ, "DOTNET_CLI_HOME": str(folder)}
                )
        return folder

    def called(language: str, operation: str, folder: Path, *arguments: str, **environment: str) -> tuple[int, str, str]:
        command = (*PROGRAMS[language][0], str(folder), operation, *arguments)
        result = subprocess.run(command, cwd=built(language), input="typed", capture_output=True, encoding="utf-8", env={**os.environ, **environment}, timeout=20, check=False)
        return result.returncode, result.stdout, result.stderr

    return called


# --- [TESTS] ----------------------------------------------------------------------------


@pytest.mark.parametrize("language", PROGRAMS)
def test_apply_preserves_progress_and_a_partial_plan(call: Callable[..., tuple[int, str, str]], tmp_path: Path, language: str) -> None:
    """Receive live progress and retain the partial plan and source position in a typed failure."""
    (tmp_path / "invoke").write_text('cat >request\nprintf "starting\\n\\036%s\\n" "$EVENT" >&2\necho "$ANSWER"\n', encoding="utf-8")
    event = {
        "kind": "runEvent",
        "id": "bd29c09b-e029-4809-8da6-67044b012aba",
        "environment": "local",
        "attempt": 1,
        "at": "2026-12-26T12:00:00Z",
        "sequence": 2**64 - 1,
        "address": "app:shop",
        "phase": {"status": "waiting", "needs": ["machine:web"], "retryIn": None},
    }
    plan = {"scope": "local", "backend": "shop", "environment": "local", "changes": None, "applications": {}, "instances": {}, "containers": [], "daemons": [], "exec": {}, "observed": None}
    diagnostic = {"message": "machine unavailable", "position": {"file": "project.ts", "line": 18}, "related": []}
    failure = {"class": "retry", "message": "machine unavailable", "cancelled": False, "diagnostics": [diagnostic], "next": None, "partial": {"kind": "partialPlan", "value": plan}}
    result = call(language, "apply", tmp_path, EVENT=json.dumps(event), ANSWER=json.dumps({"status": "failed", "failure": failure}))

    assert result == (0, f"{event['sequence']} machine:web\nretry shop\nproject.ts:18\n", "")
    assert json.loads((tmp_path / "request").read_bytes()) == {"environment": "local"}


@pytest.mark.parametrize(("language", "operation"), [*product(PROGRAMS, ("run", "start")), ("python", "start_async")])
def test_an_engine_runs_a_command_as_the_program_states_it(call: Callable[..., tuple[int, str, str]], tmp_path: Path, language: str, operation: str) -> None:
    """Find the packaged engine, keep what the program states, and give its own input to a started command alone."""
    report = """printf '<%s>\\n' "$(pwd -P)" "$REGION" "$MODE" "$@"; cat; echo reported >&2; exit 37"""
    answer = call(language, operation, tmp_path, "-c", report, "engine", "zwei Wörter", "", REGION="west", MODE="development")
    received = "" if operation == "run" else "typed"

    assert answer == (37, f"<{tmp_path.resolve()}>\n<west>\n<production>\n<zwei Wörter>\n<>\n{received}", "reported\n")


@pytest.mark.parametrize(
    ("language", "operation", "told"),
    [("python", "cancel", "cancelled stopping\n\n"), ("typescript", "cancel", "cancelled\n"), ("typescript", "expire", "cancelled stopping\n\n"), ("dotnet", "cancel", "cancelled stopping\n\n")],
)
def test_a_cancelled_command_lets_its_engine_finish_and_waits_for_no_descendant(call: Callable[..., tuple[int, str, str]], tmp_path: Path, language: str, operation: str, told: str) -> None:
    """Give an engine asked to stop the time to write its record, while a process it started still holds its output."""
    command = "exec 3>held; echo >&3; cat release 3>&- & trap 'echo stopping >&2; echo applied >record; exit 1' TERM; while :; do sleep 0.1 3>&-; done"
    held, release = tmp_path / "held", tmp_path / "release"
    os.mkfifo(held)
    os.mkfifo(release)
    with os.fdopen(os.open(held, os.O_RDONLY | os.O_NONBLOCK), "rb", buffering=0) as pipe:
        try:
            assert call(language, operation, tmp_path, "-c", command) == (1, "", told)
            assert [pipe.read(1), pipe.read(1), (tmp_path / "record").read_text(encoding="utf-8")] == [b"\n", b"", "applied\n"]
        finally:
            os.close(os.open(release, os.O_RDWR))


@pytest.mark.parametrize(
    ("language", "command", "file", "source"),
    [
        pytest.param("python", "python3 -m zirbana.evaluation", "backend.py", "from zirbana import backend\nproject = backend('studio')\n", id="python"),
        pytest.param("typescript", "node --input-type=module --eval 'await import(process.env.ZIRBANA_EVALUATOR)'", "backend.ts", "export default { backend: 'studio' };\n", id="typescript"),
    ],
)
def test_an_engine_evaluates_a_definition_with_the_sdk_that_started_it(call: Callable[..., tuple[int, str, str]], tmp_path: Path, language: str, command: str, file: str, source: str) -> None:
    """Reach the evaluator from a folder without packages, past another Python that stands first on the path."""
    (tmp_path / "python3").touch(mode=0o755)
    (tmp_path / file).write_text(source, encoding="utf-8")
    call(language, "run", tmp_path, "-c", f"exec {command} . {file}", PATH=f"{tmp_path}{os.pathsep}{os.environ['PATH']}")

    assert json.loads((tmp_path / "document.json").read_bytes())["backend"] == "studio"


@pytest.mark.parametrize(
    ("turns", "divisor", "outcome", "requests"),
    [
        pytest.param([HELD, REFUSED], 1, REFUSAL, [LEASE, "closed"], id="refused-fixture"),
        pytest.param([HELD, UNREADABLE], 1, pytest.raises(LookupError, match="PORT holds"), [LEASE, "closed"], id="unreadable-settings"),
        pytest.param([HELD, "exit 75"], 1, pytest.raises(subprocess.CalledProcessError, match="75"), [LEASE], id="engine-ending-before-its-reply"),
        pytest.param([HELD, READABLE, REFUSED], 1, REFUSAL, [LEASE, RELEASE, "closed"], id="refused-release"),
        pytest.param([HELD, READABLE, "exit 75"], 1, pytest.raises(subprocess.CalledProcessError, match="75"), [LEASE, RELEASE], id="engine-ending-before-its-release"),
        pytest.param([HELD, READABLE], 0, pytest.raises(ZeroDivisionError), [LEASE, "closed"], id="failing-test"),
        pytest.param([HELD, f"{READABLE}; exit 75"], 0, pytest.raises(ZeroDivisionError), [LEASE], id="failing-test-of-a-dead-engine"),
    ],
)
def test_a_failed_fixture_reports_its_cause_and_leaves_no_database_or_engine(tmp_path: Path, turns: list[str], divisor: int, outcome: AbstractContextManager[object], requests: list[object]) -> None:
    """Script the replies of an engine, which notes each request and then the end of its input."""
    note = """printf '%s\n' "$line" >>requests"""
    engine = scripted(tmp_path, f"\nread -r line && {note}\n".join(turns), "cat >>requests", """echo '{"params": "closed"}' >>requests""")
    with outcome, fixture(postgres(), engine=engine):
        divmod(1, divisor)

    assert [json.loads(line)["params"] for line in (tmp_path / "requests").read_text(encoding="utf-8").splitlines()] == requests


def test_fixtures_share_an_idle_engine_and_replace_one_that_died(tmp_path: Path) -> None:
    """Start an engine for the first fixture, for one inside another, and after the idle ones were killed."""
    engine = scripted(tmp_path, "echo $$ >>started", HELD, f'while read -r line; do case "$line" in *release*) {reply(1, result=None)} ;; *) {READABLE} ;; esac; done')
    started = tmp_path / "started"
    with fixture(postgres(), engine=engine):
        pass
    with fixture(postgres(), engine=engine), fixture(postgres(), engine=engine):
        pass
    pids = [int(pid) for pid in started.read_text(encoding="utf-8").split()]
    for pid in pids:
        os.kill(pid, signal.SIGKILL)
        os.waitid(os.P_PID, pid, os.WEXITED | os.WNOWAIT)
    with fixture(postgres(), engine=engine):
        pass

    assert (len(pids), len(started.read_text(encoding="utf-8").split())) == (2, 3)


def test_a_missing_engine_is_reported_with_the_way_to_name_one(tmp_path: Path) -> None:
    """Take no other `zirbana` that stands on the path."""
    (tmp_path / "zirbana").touch(mode=0o755)
    environment = {**os.environ, "PATH": f"{tmp_path}{os.pathsep}{os.environ['PATH']}", "PYTHONPATH": str(ROOT / "sdks/python/zirbana/python")}
    result = subprocess.run((sys.executable, "-S", "-c", "from zirbana.engine import Engine; Engine().run()"), capture_output=True, encoding="utf-8", env=environment, check=False)

    assert (result.returncode, "FileNotFoundError" in result.stderr, "executable" in result.stderr) == (1, True, True)
