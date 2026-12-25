"""Run one scripted engine from the client of every SDK."""

import json
import os
from pathlib import Path
import subprocess
import sys
from typing import Any
import pytest

# --- [VALUES] ---------------------------------------------------------------------------

ROOT = Path(__file__).resolve().parents[4]

ENGINE = """\
#!/bin/sh
if [ "$1" = hang ]; then echo $$ > pid; exec sleep 60; fi
exec {python} -c '
import json, os, sys
print(json.dumps({{"arguments": sys.argv[1:], "folder": os.getcwd(), "region": os.environ["REGION"], "mode": os.environ["MODE"], "input": sys.stdin.read()}}))
print("engine status", file=sys.stderr)
sys.exit(37)
' "$@"
"""

PYTHON = """\
import json, sys
from subprocess import TimeoutExpired
from zirbana.engine import Engine

folder, executable, command = sys.argv[1:]
engine = Engine(directory=folder, executable=executable, environment={"MODE": "production"})
try:
    result = engine.run(command, "two words", "", timeout=1 if command == "hang" else 20)
    print(json.dumps([result.returncode, result.stdout.decode(), result.stderr.decode()]))
except TimeoutExpired:
    print(json.dumps("ended"))
"""

TYPESCRIPT = """\
import { Engine } from 'zirbana/engine';

const [directory, executable, command] = process.argv.slice(2);
const engine = new Engine({ directory, executable, environment: { MODE: 'production' } });
const { status, signal, stdout, stderr } = await engine.run([command, 'two words', ''], { timeout: command === 'hang' ? 1000 : 20_000 });
console.log(JSON.stringify(signal === null ? [status, stdout, stderr] : 'ended'));
"""

DOTNET = """\
using System.Text.Json;
using Zirbana;

Engine engine = new() { Directory = args[0], Executable = args[1], Environment = new Dictionary<string, string> { ["MODE"] = "production" } };
using CancellationTokenSource deadline = new(args[2] == "hang" ? 1000 : 20_000);
try
{
    var output = await engine.RunAsync([args[2], "two words", ""], deadline.Token);
    Console.WriteLine(JsonSerializer.Serialize(new object[] { output.ExitStatus.ExitCode, output.StandardOutput, output.StandardError }));
}
catch (OperationCanceledException)
{
    Console.WriteLine("\\"ended\\"");
}
"""

PROJECT = """\
<Project Sdk="Microsoft.NET.Sdk">
  <PropertyGroup><TargetFramework>net11.0</TargetFramework><OutputType>Exe</OutputType><ImplicitUsings>enable</ImplicitUsings><Nullable>enable</Nullable></PropertyGroup>
  <ItemGroup><Compile Include="{engine}" /></ItemGroup>
</Project>
"""

# --- [FIXTURES] -------------------------------------------------------------------------


@pytest.fixture(scope="module", params=["python", "typescript", "dotnet"])
def client(request: pytest.FixtureRequest, tmp_path_factory: pytest.TempPathFactory) -> tuple[str, ...]:
    """Build a program that runs an engine through one SDK."""
    folder = tmp_path_factory.mktemp(request.param)
    match request.param:
        case "python":
            (folder / "client.py").write_text(PYTHON, encoding="utf-8")
            return sys.executable, str(folder / "client.py")
        case "typescript":
            (folder / "node_modules").symlink_to(ROOT / "node_modules")
            (folder / "client.mts").write_text(TYPESCRIPT, encoding="utf-8")
            return "node", str(folder / "client.mts")
        case _:
            (folder / "Client.csproj").write_text(PROJECT.format(engine=ROOT / "sdks/dotnet/Zirbana.Engine/Engine.cs"), encoding="utf-8")
            (folder / "Program.cs").write_text(DOTNET, encoding="utf-8")
            subprocess.run(("dotnet", "build", "--nologo", "--disable-build-servers", "-warnaserror", folder), check=True, stdout=subprocess.PIPE, env={**os.environ, "DOTNET_CLI_HOME": str(folder)})
            return "dotnet", str(folder / "bin/Debug/net11.0/Client.dll")


def answer(client: tuple[str, ...], folder: Path, command: str) -> Any:
    """Run a command of the scripted engine through a client, with standard input held open."""
    executable = folder / "an engine"
    executable.write_text(ENGINE.format(python=sys.executable), encoding="utf-8")
    executable.chmod(0o755)
    environment = {**os.environ, "REGION": "west", "MODE": "development"}
    reader, writer = os.pipe()
    try:
        result = subprocess.run((*client, folder, executable, command), stdin=reader, capture_output=True, env=environment, timeout=30, check=True)
    finally:
        os.close(reader)
        os.close(writer)
    return json.loads(result.stdout)


# --- [TESTS] ----------------------------------------------------------------------------


def test_an_engine_command_runs_as_the_program_states_it(client: tuple[str, ...], tmp_path: Path) -> None:
    """Keep each argument, the folder and the environment, close input, and return both streams and the status."""
    status, printed, reported = answer(client, tmp_path, "plan")

    assert (status, reported) == (37, "engine status\n")
    assert json.loads(printed) == {"arguments": ["plan", "two words", ""], "folder": str(tmp_path), "region": "west", "mode": "production", "input": ""}


def test_a_command_past_its_deadline_is_ended_and_leaves_no_process(client: tuple[str, ...], tmp_path: Path) -> None:
    """End the engine itself, not only the wait for it."""
    assert answer(client, tmp_path, "hang") == "ended"
    with pytest.raises(ProcessLookupError):
        os.kill(int((tmp_path / "pid").read_text(encoding="utf-8")), 0)
