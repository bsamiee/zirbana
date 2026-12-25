"""Put a shell in the engine's place, under a program of every SDK and under Python fixtures."""

from collections.abc import Callable
from contextlib import AbstractContextManager
from functools import cache
import json
import os
from pathlib import Path
import subprocess
import sys
import pytest
from zirbana import postgres
from zirbana.engine import Engine
from zirbana.testing import fixture, FixtureError

# --- [VALUES] ---------------------------------------------------------------------------

ROOT = Path(__file__).resolve().parents[4]

ENGINE = '#!/bin/sh\nexec /bin/sh "$@"\n'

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
    case "start":
        sys.exit(engine.start(*arguments).wait())
    case "start_async":
        sys.exit(asyncio.run(start()))
try:
    result = engine.run(*arguments, timeout=1 if operation == "cancel" else None)
except TimeoutExpired:
    sys.exit("cancelled")
sys.stdout.buffer.write(result.stdout)
sys.stderr.buffer.write(result.stderr)
sys.exit(result.returncode)
"""

TYPESCRIPT = """\
import { once } from 'node:events';
import { Engine } from 'zirbana/engine';

const [directory, operation, ...rest] = process.argv.slice(2);
const engine = new Engine({ directory, executable: '/bin/sh', environment: { MODE: 'production' } });
if (operation === 'start') {
    [process.exitCode] = await once(engine.start(rest, { stdio: 'inherit' }), 'close');
} else {
    try {
        const { status, stdout, stderr } = await engine.run(rest, operation === 'cancel' ? { signal: AbortSignal.timeout(1000) } : {});
        process.stdout.write(stdout);
        process.stderr.write(stderr);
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

Engine engine = new() { Directory = args[0], Environment = new Dictionary<string, string> { ["MODE"] = "production" } };
if (args[1] == "start")
{
    using Process process = engine.Start(args[2..]);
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
catch (OperationCanceledException)
{
    Console.Error.WriteLine("cancelled");
    return 1;
}
"""

PROJECT = f"""\
<Project Sdk="Microsoft.NET.Sdk">
  <PropertyGroup><TargetFramework>net11.0</TargetFramework><OutputType>Exe</OutputType><ImplicitUsings>enable</ImplicitUsings><Nullable>enable</Nullable></PropertyGroup>
  <ItemGroup><Compile Include="{ROOT}/sdks/dotnet/Zirbana.Engine/Engine.cs" /></ItemGroup>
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

# --- [OPERATIONS] -----------------------------------------------------------------------


def reply(request: int, **answer: object) -> str:
    """Return the shell command that answers a request of a fixture session."""
    return f"echo '{json.dumps({'jsonrpc': '2.0', 'id': request, **answer})}'"


# --- [FIXTURES] -------------------------------------------------------------------------


SETTINGS = {"HOST": "127.0.0.1", "PORT": "5432", "USER": "owner", "PASSWORD": "hush", "DATABASE": "studio", "URL": "hush", "POOL_URL": "hush", "READ_URL": "hush", "TLS": "false"}
HELD = reply(0, result="workbench")
READABLE = reply(1, result={"handle": 19, "values": SETTINGS})
UNREADABLE = reply(1, result={"handle": 19, "values": {**SETTINGS, "PORT": "0"}})
REFUSAL = {"code": -32603, "message": "lease busy", "data": "server"}
LEASE = {"request": {"postgres": {}}, "instance": "shared"}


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
                (folder / "node_modules").symlink_to(ROOT / "node_modules")
            case _:
                subprocess.run(
                    ("dotnet", "build", "--nologo", "--disable-build-servers", "-warnaserror", folder), check=True, stdout=subprocess.PIPE, env={**os.environ, "DOTNET_CLI_HOME": str(folder)}
                )
        return folder

    def called(language: str, operation: str, folder: Path, *arguments: str, **environment: str) -> tuple[int, str, str]:
        command = (*PROGRAMS[language][0], str(folder), operation, *arguments)
        result = subprocess.run(command, cwd=built(language), input="typed", capture_output=True, encoding="utf-8", env={**os.environ, **environment}, timeout=60, check=False)
        return result.returncode, result.stdout, result.stderr

    return called


# --- [TESTS] ----------------------------------------------------------------------------


@pytest.mark.parametrize(
    ("language", "operation", "received"),
    [
        ("python", "run", ""),
        ("python", "start", "typed"),
        ("python", "start_async", "typed"),
        ("typescript", "run", ""),
        ("typescript", "start", "typed"),
        ("dotnet", "run", ""),
        ("dotnet", "start", "typed"),
    ],
)
def test_an_engine_runs_a_command_as_the_program_states_it(call: Callable[..., tuple[int, str, str]], tmp_path: Path, language: str, operation: str, received: str) -> None:
    """Find the packaged engine from Python and .NET, keep what the program states, and give its own input to a started command alone."""
    report = """printf '<%s>\\n' "$(pwd -P)" "$REGION" "$MODE" "$@"; cat; echo reported >&2; exit 37"""
    answer = call(language, operation, tmp_path, "-c", report, "engine", "zwei Wörter", "", REGION="west", MODE="development")

    assert answer == (37, f"<{tmp_path.resolve()}>\n<west>\n<production>\n<zwei Wörter>\n<>\n{received}", "reported\n")


@pytest.mark.parametrize("language", PROGRAMS)
def test_a_cancelled_command_ends_its_engine_and_waits_for_no_descendant(call: Callable[..., tuple[int, str, str]], tmp_path: Path, language: str) -> None:
    """Close the pipe an engine wrote to when it dies, while a process it started still holds its output."""
    held, release = tmp_path / "held", tmp_path / "release"
    os.mkfifo(held)
    os.mkfifo(release)
    with os.fdopen(os.open(held, os.O_RDONLY | os.O_NONBLOCK), "rb", buffering=0) as pipe:
        try:
            assert call(language, "cancel", tmp_path, "-c", "exec 3>held; echo >&3; cat release 3>&- & exec sleep 90") == (1, "", "cancelled\n")
            assert [pipe.read(1), pipe.read(1)] == [b"\n", b""]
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
    ("turns", "outcome", "requests"),
    [
        pytest.param(
            [HELD, reply(1, error=REFUSAL)],
            pytest.raises(FixtureError, match="lease busy", check=lambda error: (error.code, error.data) == (-32603, "server")),
            [LEASE, "closed"],
            id="refused-fixture",
        ),
        pytest.param([HELD, UNREADABLE, reply(2, result=None)], pytest.raises(LookupError, match="PORT holds"), [LEASE, {"handle": 19}, "closed"], id="unreadable-settings"),
        pytest.param([HELD, "exit 75"], pytest.raises(EOFError), [LEASE], id="engine-ending-before-its-reply"),
        pytest.param([HELD, READABLE, f"{reply(2, result=None)}; exit 75"], pytest.raises(subprocess.CalledProcessError, match="75"), [LEASE, {"handle": 19}], id="engine-failing-after-the-release"),
    ],
)
def test_a_failed_fixture_reports_its_cause_and_leaves_no_database_or_engine(tmp_path: Path, turns: list[str], outcome: AbstractContextManager[object], requests: list[object]) -> None:
    """Script the replies of an engine, which notes each request and then the end of its input."""
    note = """printf '%s\n' "$line" >>requests"""
    engine = tmp_path / "engine"
    engine.write_text("\n".join(("#!/bin/sh", f"\nread -r line && {note}\n".join(turns), "cat >>requests", """echo '{"params": "closed"}' >>requests""")), encoding="utf-8")
    engine.chmod(0o755)
    with outcome, fixture(postgres(), engine=Engine(directory=tmp_path, executable=engine)):
        pass

    assert [json.loads(line)["params"] for line in (tmp_path / "requests").read_text(encoding="utf-8").splitlines()] == requests
