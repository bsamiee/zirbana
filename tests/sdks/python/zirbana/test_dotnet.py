"""Lease databases and run queue handlers from C#, by the exchanges every language shares and against a scripted engine."""

from collections.abc import Callable, Mapping
import json
import os
from pathlib import Path
import subprocess
import sys
from textwrap import dedent
from typing import Any, Final
import pytest

# --- [VALUES] ---------------------------------------------------------------------------

ROOT = Path(__file__).resolve().parents[4]
CONTRACT: Final[Mapping[str, Any]] = json.loads((ROOT / "tests/sdks/jobs.json").read_text(encoding="utf-8"))
PLAYED: Final = (*CONTRACT["served"], *CONTRACT["faulted"], *CONTRACT["asked"], CONTRACT["external"]["recovered"])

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
    else if (args[1] == "contract")
    {
        using JsonDocument contract = JsonDocument.Parse(File.ReadAllText(args[2]));
        (JsonElement outcomes, string failure) = (contract.RootElement.GetProperty("outcomes"), contract.RootElement.GetProperty("failure").GetString()!);
        JsonElement opening = contract.RootElement.GetProperty("opening");
        (JsonElement source, JsonElement worker) = (opening.GetProperty("source"), opening.GetProperty("worker"));
        JsonElement retry = worker.GetProperty("retry");
        QueueReceiverConnection queue = new("postgres", source.GetProperty("url").GetString()!, source.GetProperty("pool_url").GetString()!, source.GetProperty("name").GetString()!, false);
        using CancellationTokenSource stop = new();
        WorkOptions options = new()
        {
            Slots = opening.GetProperty("slots").GetUInt16(),
            Timeout = Span(worker.GetProperty("timeout")),
            Retry = new(retry.GetProperty("attempts").GetInt32(), Span(retry.GetProperty("initial")), Span(retry.GetProperty("cap"))),
            Version = worker.GetProperty("version").GetString(),
            Failed = (job, error) => { lock (seen) seen.Add($"{job.Id} {error.Message}"); },
        };
        await new Engine { Directory = args[0], Executable = "node" }.WorkAsync(queue, async (job, cancelled) =>
        {
            if (job.Payload.ValueKind is JsonValueKind.Null)
            {
                JsonElement payment = await job.StepExternalAsync<JsonElement>("charge", (key, receipt) =>
                {
                    lock (seen) seen.Add($"effect {key} {receipt}");
                    return Task.FromResult<EffectOutcome<JsonElement>>(new EffectOutcome<JsonElement>.Applied(JsonSerializer.SerializeToElement(new { amount = 7 }), receipt));
                }, key => throw new InvalidOperationException($"Repeated charge {key}"));
                lock (seen) seen.Add($"result {payment}");
                return Outcome.Completed;
            }

            foreach (JsonElement word in job.Payload[job.Attempt - 1].EnumerateArray())
            {
                if (await FollowAsync(word, job, cancelled) is { } answer) return answer;
            }

            return Outcome.Completed;
        }, options, stop.Token);

        async Task<Outcome?> FollowAsync(JsonElement word, Job<JsonElement> job, CancellationToken cancelled)
        {
            if (word.ValueKind is JsonValueKind.Object && word.TryGetProperty("step", out JsonElement step))
            {
                JsonElement result = await job.StepAsync(step.GetString()!, async () =>
                {
                    lock (seen) seen.Add($"effect {step}");
                    await Task.Yield();
                    foreach (JsonElement asked in word.TryGetProperty("asks", out JsonElement asks) ? asks.EnumerateArray() : default)
                    {
                        await FollowAsync(asked, job, cancelled);
                    }

                    return word.TryGetProperty("returns", out JsonElement returned) ? returned : throw new IOException(failure);
                });
                lock (seen) seen.Add($"result {JsonSerializer.Serialize(result)}");
                return null;
            }

            if (word.ValueKind is JsonValueKind.Object && word.TryGetProperty("sleep", out JsonElement duration))
            {
                await job.SleepAsync(Span(duration));
                return null;
            }

            if (word.ValueKind is JsonValueKind.Object && word.TryGetProperty("wait", out JsonElement name))
            {
                string answer;
                try
                {
                    answer = JsonSerializer.Serialize(new { signal = await job.WaitAsync<JsonElement>(name.GetString()!, Span(word.GetProperty("timeout"))) });
                }
                catch (TimeoutException)
                {
                    answer = "\\"timeout\\"";
                }

                lock (seen) seen.Add($"result {answer}");
                return null;
            }

            if (word.ValueKind is JsonValueKind.Object)
            {
                JsonElement stated = outcomes.GetProperty(word.GetProperty("answers").GetString()!);
                return stated.TryGetProperty("retry", out JsonElement again)
                    ? Outcome.Retry(Span(again.GetProperty("delay")))
                    : Outcome.Failed(stated.GetProperty("failed").TryGetProperty("reason", out JsonElement reason) ? reason.GetString() : null);
            }

            switch (word.GetString())
            {
                case "stop": stop.Cancel(); break;
                case "fail": throw new IOException(failure);
                case var held and ("hold" or "absorb"):
                    try
                    {
                        await Task.Delay(Timeout.Infinite, cancelled);
                    }
                    catch (OperationCanceledException)
                    {
                        lock (seen) seen.Add("cancelled");
                        if (held == "hold") throw;
                    }

                    break;
                case var unknown: throw new InvalidDataException(unknown);
            }

            return null;
        }

        static TimeSpan Span(JsonElement text) => TimeSpan.FromMicroseconds(long.Parse(text.GetString()!.AsSpan()[..^2]));
    }
    else if (args[1] is "schedule" or "subscribe" or "decode")
    {
        using CancellationTokenSource stop = new();
        Task handle(Job<Order> job, CancellationToken cancelled)
        {
            lock (seen) seen.Add($"{job.Position} {job.Payload.Card}");
            return Task.CompletedTask;
        }

        Action<Job<JsonElement>, Exception> failed = (job, error) => { lock (seen) seen.Add($"{job.Id} {error.GetType().Name}"); };
        await (args[1] is "subscribe"
            ? engine.SubscribeAsync(
                new MessageConnection<StreamConnection, Order>(new("postgres", "postgresql://direct", "postgresql://pool", "shop_events", "shop", false)), "thumbnails", handle, new() { From = InitialPosition.At(12), Json = JsonSerializerOptions.Web }, stop.Token)
            : engine.WorkAsync(
                new MessageConnection<QueueReceiverConnection, Order>(Receipts()),
                handle,
                new() { Json = JsonSerializerOptions.Web, Failed = failed, Schedules = args[1] is "schedule" ? [new("0 4 * * * [Europe/Vienna]", "digest", MissedTimes.Skip), new("@hourly")] : [] },
                stop.Token));
    }
    else if (args[1] is "together")
    {
        await engine.WorkAsync(Receipts(), async (job, cancelled) =>
        {
            TaskCompletionSource met = new();
            string[] taken = await Task.WhenAll(
                job.StepAsync("outer", async () =>
                {
                    await met.Task;
                    return await job.StepAsync("inner", () => Task.FromResult("nested"));
                }),
                job.StepAsync("beside", () =>
                {
                    met.SetResult();
                    return Task.FromResult("passed");
                }));
            lock (seen) seen.AddRange(taken);
            await job.StepAsync("mail", async () =>
            {
                try
                {
                    await job.SleepAsync(TimeSpan.FromHours(1));
                }
                catch (EngineException error)
                {
                    lock (seen) seen.Add(error.Message);
                }
            });
            await job.SleepAsync(TimeSpan.FromHours(1));
        });
    }
    else
    {
        using CancellationTokenSource stop = new();
        TaskCompletionSource stopped = new();
        SafeWaitHandle? kept = null;
        WorkOptions options = new()
        {
            Slots = (ushort)(args[1] == "work" ? 4 : 1),
            Timeout = TimeSpan.FromMinutes(2),
            Failed = (job, error) =>
            {
                lock (seen) seen.Add($"{job.Id} {error.GetType().Name}");
                if (args[1] == "unreported") throw new ObjectDisposedException("logger");
            },
        };
        await engine.WorkAsync(Receipts(), async (job, cancelled) =>
        {
            switch (job.Payload.ValueKind is JsonValueKind.Array ? "stop" : job.Payload.GetString())
            {
                case "stop": stop.Cancel(); stopped.SetResult(); return Outcome.Completed;
                case "ignore": await stopped.Task; return Outcome.Completed;
                case "throw": throw new InvalidDataException("no such order");
                case "keep": kept = cancelled.WaitHandle.SafeWaitHandle; return Outcome.Completed;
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

static QueueReceiverConnection Receipts() => new("postgres", "postgresql://direct", "postgresql://pool", "receipts", false);

internal sealed record Order(string Card);
"""

VALUES = {"HOST": "127.0.0.1", "PORT": "5432", "USER": "app", "PASSWORD": "hush", "DATABASE": "leased", "URL": "a", "POOL_URL": "b", "READ_URL": "c", "TLS": "false"}

# --- [FIXTURES] -------------------------------------------------------------------------


@pytest.fixture(scope="module")
def client(tmp_path_factory: pytest.TempPathFactory) -> Path:
    """Build one program that leases a database or works a queue."""
    folder = tmp_path_factory.mktemp("dotnet")
    (folder / "Client.csproj").write_text(PROJECT, encoding="utf-8")
    (folder / "Program.cs").write_text(CLIENT, encoding="utf-8")
    subprocess.run(("dotnet", "build", "--nologo", "--disable-build-servers", "-warnaserror", folder), check=True, env={**os.environ, "DOTNET_CLI_HOME": str(folder)})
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


LEASE = """\
emit({{"jsonrpc": "2.0", "id": 0, "result": "session"}})
read()
emit({{"jsonrpc": "2.0", "id": 1, {answer}}})
read()
"""

# --- [TESTS] ----------------------------------------------------------------------------


@pytest.mark.parametrize(
    ("answer", "seen"),
    [
        pytest.param(f'"result": {{"handle": 1, "values": {VALUES}}}', "leased", id="read"),
        pytest.param(f'"result": {{"handle": 1, "values": {VALUES | {"PORT": "0"}}}}', "ZIRBANA_DB_PORT", id="malformed"),
        pytest.param('"error": {"code": -32603, "message": "no image for postgres"}', "no image for postgres", id="refused"),
    ],
)
def test_a_leased_database_is_given_back_however_its_scope_ends(exchange: Callable[[str, str], tuple[list[str], list[Any]]], answer: str, seen: str) -> None:
    """Ask for what the resource declares, and close the session after a read, a malformed value and a refusal."""
    (message,), received = exchange("fixture", LEASE.format(answer=answer))

    assert seen in message
    assert "zirbana exec" not in message
    request = {"request": {"postgres": {"extensions": ["pg_trgm"]}}, "instance": "own"}
    assert received == [{"jsonrpc": "2.0", "id": 1, "method": "fixture", "params": request}, "closed"]


@pytest.mark.parametrize("row", [pytest.param(row, id=row["name"]) for row in PLAYED])
def test_the_worker_keeps_the_contract(client: Path, tmp_path: Path, row: Mapping[str, Any]) -> None:
    """Follow the words of each payload, one list for each attempt."""
    (tmp_path / "internal").write_bytes((ROOT / "tests/sdks/engine.js").read_bytes())
    (tmp_path / "work.json").write_text(json.dumps(row), encoding="utf-8")
    raised = {"failed": f"System.IO.IOException: {CONTRACT['failure']}", "refused": f"Zirbana.EngineException: {CONTRACT['failure']}"}
    outcomes = CONTRACT["outcomes"] | {name: {"retry": {"delay": None, "reason": reason}} for name, reason in raised.items()}

    def stated(answer: Any) -> object:
        match answer:
            case {"outcome": outcome, **lease}:
                return {"complete": {**lease, "outcome": outcomes[outcome]}}
            case {"failed": {"reason": reason, **call}}:
                return {"failed": {**call, "reason": raised.get(reason, reason)}}
            case _:
                return answer

    def told(turn: list[Any]) -> list[str]:
        return sorted(json.dumps(stated(answer), sort_keys=True) for answer in turn)

    printed = subprocess.run(("dotnet", client, tmp_path, "contract", ROOT / "tests/sdks/jobs.json"), stdin=subprocess.DEVNULL, capture_output=True, check=True, timeout=40).stdout
    seen = json.loads(printed)
    answers = [json.loads(line) for line in (tmp_path / "answers").read_text(encoding="utf-8").splitlines()]

    failures = [answer["id"] for turn in row["turns"] for answer in turn["worker"] if "outcome" in answer and answer["outcome"] in raised]
    failure = seen.pop() if "fails" in row else "EngineException"
    assert failure.startswith("EngineException")
    assert str(row.get("status") or "") in failure
    assert sorted(seen) == sorted((
        *(f"{job} {CONTRACT['failure']}" for job in failures),
        *("cancelled" for _ in row.get("reasons", [])),
        *(f"effect {name}" for name in row.get("effects", [])),
        *(f"result {json.dumps(result, separators=(',', ':'))}" for result in row.get("results", [])),
    ))
    assert f'"{answers[0][0].pop("protocol")}"' in (ROOT / "sdks/dotnet/Zirbana.Engine/Protocol.g.cs").read_text(encoding="utf-8")
    assert [told(turn) for turn in answers] == [told(turn) for turn in ([CONTRACT["opening"]], *(turn["worker"] for turn in row["turns"])) if turn]


def test_a_settled_job_leaves_no_wait_handle_open(exchange: Callable[[str, str], tuple[list[str], list[Any]]]) -> None:
    """Read the wait handle of a handler's token, and look at it once the worker has ended."""
    seen, _ = exchange("work", 'read()\ndeliver("keep")\nread()\ndeliver("stop")\nread()\nread()\nemit("shutdown")\nread()\n')

    assert seen == []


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
        pytest.param('{"refused":{"code":"invalid-argument"}}', id="unaddressed-refusal"),
        pytest.param('{"work":{"id":"next","attempt":1}}', id="incomplete-work"),
        pytest.param('{"cancel":{"id":"wait"}}', id="unaddressed-cancellation"),
        pytest.param('{"work":{"id":"ne', id="cut-off"),
        pytest.param('"paused"', id="unknown-word"),
        pytest.param("{}", id="empty"),
    ],
)
def test_a_line_the_worker_cannot_read_ends_it_and_is_shown(exchange: Callable[[str, str], tuple[list[str], list[Any]]], line: str) -> None:
    """Write a line of another protocol version while a handler runs, and end that handler with the worker."""
    seen, _ = exchange(
        "work",
        f"""\
        read()
        deliver("wait")
        print({line!r}, flush=True)
        while read():
            pass
        """,
    )

    (failure,) = seen
    assert failure.startswith("EngineException")
    assert line in failure


@pytest.mark.parametrize(
    ("subject", "payload", "seen", "opened"),
    [
        pytest.param("decode", {"card": "4242"}, ["7 4242"], {}, id="typed"),
        pytest.param("decode", ["4242"], ["wait JsonException"], {}, id="another-type"),
        pytest.param(
            "schedule",
            {"card": "4242"},
            ["7 4242"],
            {"schedules": [{"cron": "0 4 * * * [Europe/Vienna]", "name": "digest", "missed": "skip"}, {"cron": "@hourly", "missed": "newest"}]},
            id="scheduled",
        ),
        pytest.param("subscribe", {"card": "4242"}, ["7 4242"], {"group": {"name": "shop/thumbnails", "from": {"at": 12}}}, id="record"),
    ],
)
def test_a_typed_connection_opens_its_worker_and_hands_over_its_type(
    exchange: Callable[[str, str], tuple[list[str], list[Any]]], subject: str, payload: object, seen: list[str], opened: Mapping[str, Any]
) -> None:
    """Deliver the declared type and another one to a queue, one with schedules and a stream."""
    work = {"id": "wait", "delivery": "wait", "attempt": 1, "enqueued": "2026-12-23T08:00:00Z", "position": 7, "headers": {}, "payload": payload}
    found, received = exchange(
        subject,
        f"""\
        read()
        emit({{"work": {work!r}}})
        read()
        emit("shutdown")
        read()
        """,
    )

    opening = received[0]
    assert found == seen
    assert {name: stated[name] for stated in (opening["source"], opening["worker"]) for name in ("schedules", "group") if name in stated} == opened
    assert (received[1]["complete"]["outcome"] == "completed") == (seen == ["7 4242"])


def test_calls_run_side_by_side_and_name_the_step_around_them(exchange: Callable[[str, str], tuple[list[str], list[Any]]]) -> None:
    """Let one step wait for the other and take a step of its own, and refuse a sleep in the effect of a step."""
    seen, received = exchange(
        "together",
        """\
        read()
        deliver("a")
        while True:
            call = json.loads(read()).get("ask")
            if call is None:
                continue
            if call["operation"]["kind"] == "step":
                emit({"recorded": {name: call[name] for name in ("delivery", "request", "result") if name in call}})
            elif "within" in call:
                emit({"refused": {"delivery": "a", "request": call["request"], "reason": "no sleep in an effect"}})
            else:
                break
        emit({"cancel": {"id": "a", "delivery": "a", "attempt": 1, "reason": "suspended"}})
        emit("shutdown")
        read()
        """,
    )

    calls = [line["ask"] for line in received if isinstance(line, dict) and "ask" in line]
    steps = [(call["request"], call.get("within"), call["operation"]["name"]) for call in calls if "result" not in call]
    assert seen == ["nested", "passed", "no sleep in an effect"]
    assert steps == [(1, None, "outer"), (2, None, "beside"), (3, 1, "inner"), (4, None, "mail"), (5, 4, "sleep"), (6, None, "sleep")]
    assert {call["operation"]["name"]: call["result"] for call in calls if "result" in call} == {"beside": "passed", "inner": "nested", "outer": "nested", "mail": None}
    assert received[-2:] == [{"ask": {"delivery": "a", "request": 6, "operation": {"kind": "sleep", "name": "sleep"}, "delay": "3600000000us"}}, "closed"]
