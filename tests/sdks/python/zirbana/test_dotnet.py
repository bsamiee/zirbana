"""Lease databases and run queue handlers from C# against a scripted engine."""

from collections.abc import Callable
import json
import os
from pathlib import Path
import subprocess
import sys
from textwrap import dedent
from typing import Any
import pytest

# --- [VALUES] ---------------------------------------------------------------------------

ROOT = Path(__file__).resolve().parents[4]

PROJECT = f"""\
<Project Sdk="Microsoft.NET.Sdk">
  <PropertyGroup><TargetFramework>net11.0</TargetFramework><OutputType>Exe</OutputType><ImplicitUsings>enable</ImplicitUsings><Nullable>enable</Nullable></PropertyGroup>
  <ItemGroup><ProjectReference Include="{ROOT / "sdks/dotnet/Zirbana.Engine/Zirbana.Engine.csproj"}" /></ItemGroup>
</Project>
"""

CLIENT = """\
using System.Text.Json;
using Microsoft.Win32.SafeHandles;
using Zirbana;

Engine engine = new() { Executable = args[0] };
List<string> seen = [];
try
{
    if (args[1] == "fixture")
    {
        Resource<RelationalDatabaseConnection> database = new("shop", "ZIRBANA_DB", RelationalDatabaseConnection.Read, "{\\"postgres\\":{\\"extensions\\":[\\"pg_trgm\\"]}}");
        await using Fixture fixture = await engine.FixtureAsync(database, dedicated: true);
        seen.Add(fixture.Connection.Database);
    }
    else
    {
        QueueReceiverConnection queue = new("postgres", "postgresql://direct", "postgresql://pool", "receipts", false);
        using CancellationTokenSource stop = new();
        TaskCompletionSource stopped = new();
        SafeWaitHandle? kept = null;
        WorkerOptions options = new()
        {
            Slots = (ushort)(args[1] == "work" ? 5 : 1),
            Timeout = TimeSpan.FromMinutes(2),
            Failed = (job, error) =>
            {
                lock (seen) seen.Add($"{job.Id} {error.GetType().Name}");
                if (args[1] == "unreported") throw new ObjectDisposedException("logger");
            },
        };
        await engine.WorkAsync(queue, async (job, cancelled) =>
        {
            switch (job.Payload.ValueKind is JsonValueKind.Array ? "stop" : job.Payload.GetString())
            {
                case "stop": stop.Cancel(); stopped.SetResult(); return Outcome.Completed;
                case "ignore": await stopped.Task; return Outcome.Completed;
                case "throw": throw new InvalidDataException("no such order");
                case "reject": return Outcome.Failed("paid twice");
                case "keep": kept = cancelled.WaitHandle.SafeWaitHandle; return Outcome.Completed;
                case "delay": return Outcome.Retry(TimeSpan.FromMilliseconds(1.5));
                default: await Task.Delay(Timeout.Infinite, cancelled); return Outcome.Completed;
            }
        }, options, stop.Token);
        if (kept is { IsClosed: false }) seen.Add("an open wait handle");
    }
}
catch (Exception error)
{
    seen.Add($"{error.GetType().Name} {error.Message}");
}

Console.WriteLine(JsonSerializer.Serialize(seen));
"""

VALUES = {"HOST": "127.0.0.1", "PORT": "5432", "USER": "app", "PASSWORD": "hush", "DATABASE": "leased", "URL": "a", "POOL_URL": "b", "READ_URL": "c", "TLS": "false"}

# --- [FIXTURES] -------------------------------------------------------------------------


@pytest.fixture(scope="module")
def client(tmp_path_factory: pytest.TempPathFactory) -> Path:
    """Build one program that leases a database or works a queue."""
    folder = tmp_path_factory.mktemp("dotnet")
    (folder / "Client.csproj").write_text(PROJECT, encoding="utf-8")
    (folder / "Program.cs").write_text(CLIENT, encoding="utf-8")
    subprocess.run(("dotnet", "build", "--nologo", "--disable-build-servers", "-warnaserror", folder), check=True, stdout=subprocess.PIPE, env={**os.environ, "DOTNET_CLI_HOME": str(folder)})
    return folder / "bin/Debug/net11.0/Client.dll"


@pytest.fixture
def exchange(client: Path, tmp_path: Path) -> Callable[[str, str], tuple[list[str], list[Any]]]:
    """Run the client against a script, and return what it saw and every line the script received."""

    def run(subject: str, script: str) -> tuple[list[str], list[Any]]:
        executable, received = tmp_path / "engine", tmp_path / "received"
        prelude = dedent(f"""\
            #!{sys.executable}
            import json, os, signal, sys

            def read():
                line = sys.stdin.readline()
                with open({str(received)!r}, "a") as log:
                    log.write(line or '"closed"\\n')
                return line

            def emit(event):
                print(json.dumps(event), flush=True)

            def deliver(token, payload=None):
                emit({{"work": {{"id": token, "delivery": token, "attempt": 1, "enqueued": "2026-12-23T08:00:00.123456789Z", "headers": {{}}, "payload": payload or token}}}})

            signal.alarm(20)
            """)
        executable.write_text(prelude + dedent(script), encoding="utf-8")
        executable.chmod(0o755)
        printed = subprocess.run(("dotnet", client, executable, subject), stdin=subprocess.DEVNULL, capture_output=True, check=True, timeout=40).stdout
        return json.loads(printed), [json.loads(line) for line in received.read_text(encoding="utf-8").splitlines()]

    return run


# --- [TESTS] ----------------------------------------------------------------------------

LEASE = """\
emit({{"jsonrpc": "2.0", "id": 0, "result": "session"}})
read()
emit({{"jsonrpc": "2.0", "id": 1, {answer}}})
read()
"""


@pytest.mark.parametrize(
    ("answer", "seen"),
    [
        pytest.param(f'"result": {{"handle": 1, "values": {VALUES}}}', ["leased"], id="read"),
        pytest.param(f'"result": {{"handle": 1, "values": {VALUES | {"PORT": "0"}}}}', ["ZIRBANA_DB_PORT"], id="malformed"),
        pytest.param('"error": {"code": -32603, "message": "no image for postgres"}', ["no image for postgres"], id="refused"),
    ],
)
def test_a_leased_database_is_given_back_however_its_scope_ends(exchange: Callable[[str, str], tuple[list[str], list[Any]]], answer: str, seen: list[str]) -> None:
    """Ask for what the resource declares, and close the session after a read, a malformed value and a refusal."""
    found, received = exchange("fixture", LEASE.format(answer=answer))

    assert [want in text and "zirbana exec" not in text for want, text in zip(seen, found, strict=True)] == [True]
    request = {"request": {"postgres": {"extensions": ["pg_trgm"]}}, "instance": "own"}
    assert received == [{"jsonrpc": "2.0", "id": 1, "method": "fixture", "params": request}, "closed"]


def test_every_delivery_is_settled_once_with_the_outcome_of_its_handler(exchange: Callable[[str, str], tuple[list[str], list[Any]]]) -> None:
    """Return, throw, reject, delay and outlast a deadline side by side, then drain and leave nothing open."""
    seen, received = exchange(
        "work",
        """\
        read()
        for token in ("throw", "reject", "delay", "wait", "keep"):
            deliver(token)
        for _ in range(4):
            read()
        emit({"cancel": {"id": "wait", "delivery": "wait", "attempt": 1, "reason": "timeout"}})
        read()
        deliver("stop")
        read()
        read()
        emit("shutdown")
        read()
        """,
    )

    opening, *settled, closed = received
    assert f'"{opening.pop("protocol")}"' in (ROOT / "sdks/dotnet/Zirbana.Engine/Protocol.g.cs").read_text(encoding="utf-8")
    assert opening == {"source": {"url": "postgresql://direct", "pool_url": "postgresql://pool", "name": "receipts"}, "slots": 5, "worker": {"timeout": "120000000us", "retry": {"jitter": False}}}
    assert closed == "closed"
    assert "shutdown" in settled
    outcomes = {line["complete"]["delivery"]: line["complete"]["outcome"] for line in settled if line != "shutdown"}
    assert outcomes == {
        "throw": {"retry": {"delay": None, "reason": "System.IO.InvalidDataException: no such order"}},
        "reject": {"failed": {"reason": "paid twice"}},
        "delay": {"retry": {"delay": "1500us", "reason": None}},
        "wait": {"retry": {"delay": None, "reason": "System.Threading.Tasks.TaskCanceledException: A task was canceled."}},
        "keep": "completed",
        "stop": "completed",
    }
    assert len(settled) == len(outcomes) + 1
    assert sorted(seen) == ["throw InvalidDataException", "wait TaskCanceledException"]


def test_an_engine_that_dies_ends_its_handlers_and_reports_its_status(exchange: Callable[[str, str], tuple[list[str], list[Any]]]) -> None:
    """Leave a handler waiting for a cancellation that no engine can send any more."""
    seen, _ = exchange("work", 'read()\ndeliver("wait")\nos._exit(75)\n')

    assert seen[0] == "wait TaskCanceledException"
    assert "status 75" in seen[1]


def test_an_error_nobody_can_report_ends_the_worker(exchange: Callable[[str, str], tuple[list[str], list[Any]]]) -> None:
    """Throw from a handler and from the report of it, and leave the delivery to the engine."""
    seen, received = exchange("unreported", 'read()\ndeliver("throw")\nread()\n')

    assert seen[0] == "throw InvalidDataException"
    assert seen[1].startswith("AggregateException")
    assert "logger" in seen[1]
    assert received[1:] == ["closed"]


def test_the_engine_is_read_while_handlers_outlast_their_slot(exchange: Callable[[str, str], tuple[list[str], list[Any]]]) -> None:
    """Give one slot to a third job while two handlers that ignored their cancellation still run and wait for it."""
    seen, received = exchange(
        "narrow",
        """\
        read()
        for token in ("first", "second"):
            deliver(token, "ignore")
            emit({"cancel": {"id": token, "delivery": token, "attempt": 1, "reason": "timeout"}})
        deliver("stop")
        for _ in range(4):
            read()
        emit("shutdown")
        read()
        """,
    )

    assert seen == []
    assert sorted(line["complete"]["delivery"] for line in received[1:-1] if line != "shutdown") == ["first", "second", "stop"]


def test_a_payload_reaches_its_handler_however_deep_it_nests(exchange: Callable[[str, str], tuple[list[str], list[Any]]]) -> None:
    """Nest past the depth a JSON reader accepts unless told otherwise."""
    seen, received = exchange(
        "work",
        """\
        read()
        deliver("deep", json.loads("[" * 200 + "]" * 200))
        read()
        read()
        emit("shutdown")
        read()
        """,
    )

    assert seen == []
    assert {"complete": {"id": "deep", "delivery": "deep", "outcome": "completed"}} in received


@pytest.mark.parametrize(
    "line",
    [
        pytest.param('{"refused":{"delivery":"wait","code":"invalid-argument"}}', id="refusal"),
        pytest.param('{"work":{"id":"next","attempt":1}}', id="incomplete-work"),
        pytest.param('{"cancel":{"id":"wait"}}', id="unaddressed-cancellation"),
        pytest.param('{"work":{"id":"ne', id="cut-off"),
        pytest.param('"paused"', id="unknown-word"),
        pytest.param("{}", id="empty"),
    ],
)
def test_a_line_the_worker_cannot_read_ends_it_and_is_shown(exchange: Callable[[str, str], tuple[list[str], list[Any]]], line: str) -> None:
    """Write a line of another protocol version while a handler runs, and end that handler with the worker."""
    seen, received = exchange(
        "work",
        f"""\
        read()
        deliver("wait")
        print({line!r}, flush=True)
        while read():
            pass
        """,
    )

    assert seen[0] == "wait TaskCanceledException"
    assert seen[1].startswith("EngineException")
    assert line in seen[1]
    assert received[-1] == "closed"
