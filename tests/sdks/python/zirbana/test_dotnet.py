"""Lease databases and run queue handlers from C#, by the exchanges every language shares and against a scripted engine."""

from collections.abc import Callable, Mapping
import json
import os
from pathlib import Path
import subprocess
import sys
from textwrap import dedent
from typing import Any, Final
from uuid import uuid4
import pytest
from zirbana.jobs import PROTOCOL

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
using System.Collections.Concurrent;
using System.Text.Json;
using Microsoft.Win32.SafeHandles;
using Zirbana;

Engine engine = new() { Executable = args[0] };
List<string> seen = [];
try
{
    if (args[1] == "follow")
    {
        Zirbana.Operations.RunFollowInput request = new() { Id = Guid.NewGuid(), After = ulong.MaxValue - 3 };
        try
        {
            await engine.InvokeAsync(Zirbana.Operations.Requests.RunFollow, request, new Changes(seen));
        }
        catch (OperationException error) when (error.Follow is { } follow)
        {
            seen.Add(JsonSerializer.Serialize(follow, JsonSerializerOptions.Web));
        }
    }
    else if (args[1] == "detach")
    {
        using CancellationTokenSource stop = new();
        try
        {
            var submitted = await engine.InvokeAsync(Zirbana.Operations.Requests.Apply, new() { Detach = true }, new Interrupt(stop), stop.Token);
            if (submitted is Zirbana.Operations.OperationResultCompleted<Zirbana.Operations.ApplyReport>
                { Result: Zirbana.Operations.ApplyReportReceipt { Value: var run } } && stop.IsCancellationRequested)
                seen.Add(run.Id.ToString());
        }
        catch (OperationCanceledException error) when (error.InnerException is OperationException { Follow: { } recovery })
        {
            seen.Add(JsonSerializer.Serialize(recovery, JsonSerializerOptions.Web));
        }
    }
    else if (args[1] == "fixture")
    {
        Resource<RelationalDatabaseConnection> database = new("shop", "ZIRBANA_DB", RelationalDatabaseConnection.Read, "{\\"postgres\\":{\\"extensions\\":[\\"pg_trgm\\"]}}");
        await using Fixture fixture = await engine.FixtureAsync(database, dedicated: true);
        seen.Add(JsonSerializer.Serialize(new { fixture.Connection.Database, fixture.Connection.Port }));
    }
    else if (args[1] == "contract")
    {
        using JsonDocument contract = JsonDocument.Parse(File.ReadAllText(args[2]));
        (JsonElement outcomes, string failure) = (contract.RootElement.GetProperty("outcomes"), contract.RootElement.GetProperty("failure").GetString()!);
        JsonElement opening = contract.RootElement.GetProperty("opening");
        (JsonElement source, JsonElement worker) = (opening.GetProperty("source"), opening.GetProperty("worker"));
        JsonElement retry = worker.GetProperty("retry");
        QueueReceiverConnection queue = new("postgres", source.GetProperty("url").GetString()!, source.GetProperty("pool_url").GetString()!, source.GetProperty("name").GetString()!, false);
        ConcurrentQueue<string> effects = new();
        ConcurrentQueue<object> results = new();
        ConcurrentQueue<object> failures = new();
        int cancellations = 0;
        using CancellationTokenSource stop = new();
        WorkOptions options = new()
        {
            Slots = opening.GetProperty("slots").GetUInt16(),
            Timeout = Span(worker.GetProperty("timeout")),
            Retry = new(retry.GetProperty("attempts").GetInt32(), Span(retry.GetProperty("initial")), Span(retry.GetProperty("cap"))),
            Version = worker.GetProperty("version").GetString(),
            Failed = (job, error) =>
            {
                string outcome = error switch { IOException => "failed", EngineException => "refused", _ => throw error };
                failures.Enqueue(new { id = job.Id, outcome, reason = error.Message });
            },
        };
        Task working = new Engine { Directory = args[0], Executable = "node" }.WorkAsync(queue, async (job, cancelled) =>
        {
            if (job.Payload.ValueKind is JsonValueKind.Null)
            {
                JsonElement payment = await job.StepExternalAsync<JsonElement>("charge", (key, receipt) =>
                {
                    effects.Enqueue($"{key} {receipt}");
                    return Task.FromResult<EffectOutcome<JsonElement>>(new EffectOutcome<JsonElement>.Applied(JsonSerializer.SerializeToElement(new { amount = 7 }), receipt));
                }, key => throw new InvalidOperationException($"Repeated charge {key}"));
                results.Enqueue(payment);
                return Outcome.Completed;
            }

            foreach (JsonElement word in job.Payload[job.Attempt - 1].EnumerateArray())
            {
                if (await FollowAsync(word, job, cancelled) is { } answer) return answer;
            }

            return Outcome.Completed;
        }, options, stop.Token);

        try
        {
            await working;
            Report(false);
        }
        catch (EngineException error) when (error.InnerException is null or JsonException)
        {
            Report(true);
        }
        return;

        void Report(bool failed) => Console.WriteLine(JsonSerializer.Serialize(new { failed, failures, cancellations, effects, results }));

        async Task<Outcome?> FollowAsync(JsonElement word, Job<JsonElement> job, CancellationToken cancelled)
        {
            if (word.ValueKind is JsonValueKind.Object && word.TryGetProperty("step", out JsonElement step))
            {
                string label = step.GetString()!;
                JsonElement result = await job.StepAsync(label, async () =>
                {
                    effects.Enqueue(label);
                    foreach (JsonElement asked in word.TryGetProperty("asks", out JsonElement asks) ? asks.EnumerateArray() : default)
                    {
                        await FollowAsync(asked, job, cancelled);
                    }

                    return word.TryGetProperty("returns", out JsonElement returned) ? returned : throw new IOException(failure);
                });
                results.Enqueue(result);
                return null;
            }

            if (word.ValueKind is JsonValueKind.Object && word.TryGetProperty("sleep", out JsonElement duration))
            {
                await job.SleepAsync(Span(duration));
                return null;
            }

            if (word.ValueKind is JsonValueKind.Object && word.TryGetProperty("wait", out JsonElement name))
            {
                object answer;
                try
                {
                    answer = new { signal = await job.WaitAsync<JsonElement>(name.GetString()!, Span(word.GetProperty("timeout"))) };
                }
                catch (TimeoutException)
                {
                    answer = "timeout";
                }

                results.Enqueue(answer);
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
                        Interlocked.Increment(ref cancellations);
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

        Action<Job<JsonElement>, Exception> failed = (job, error) =>
        {
            if (error is not JsonException) throw error;
            lock (seen) seen.Add(job.Id);
        };
        await (args[1] is "subscribe"
            ? engine.SubscribeAsync(
                new MessageConnection<StreamConnection, Order>(new("postgres", "postgresql://direct", "postgresql://pool", "shop_events", "shop", false)), "thumbnails", handle, new() { From = InitialPosition.At(12), Json = JsonSerializerOptions.Web }, stop.Token)
            : engine.WorkAsync(
                new MessageConnection<QueueReceiverConnection, Order>(Receipts()),
                handle,
                new() { Json = JsonSerializerOptions.Web, Failed = failed, Schedules = args[1] is "schedule" ? [new("0 4 * * * [Europe/Vienna]", "digest", MissedTimes.Skip), new("@hourly")] : [] },
                stop.Token));
    }
    else if (args[1] is "replay" or "signal" or "sleep")
    {
        await engine.WorkAsync(Receipts(), async (job, cancelled) =>
        {
            try
            {
                Task pending = args[1] switch
                {
                    "signal" => job.WaitAsync<int>("reserved", TimeSpan.FromMinutes(1)),
                    "sleep" => job.SleepAsync(TimeSpan.FromMinutes(1)),
                    _ => job.StepAsync<int>("reserve", () => throw new InvalidOperationException()),
                };
                await pending;
            }
            catch (JsonException)
            {
                lock (seen) seen.Add(job.Id);
            }
        });
    }
    else if (args[1] is "charge")
    {
        using CancellationTokenSource stop = new();
        await engine.WorkAsync(Receipts(), async (job, cancelled) =>
        {
            Guid result = await job.StepExternalAsync<Guid>("charge", (key, receipt) =>
            {
                stop.Cancel();
                if (job.Payload.ValueKind is JsonValueKind.Object)
                    throw new EffectUnknownException(job.Payload.GetProperty("other").GetString()!);
                return Task.FromResult<EffectOutcome<Guid>>(receipt is null
                    ? new EffectOutcome<Guid>.Absent()
                    : new EffectOutcome<Guid>.Applied(job.Payload.GetGuid()));
            }, key =>
            {
                lock (seen) seen.Add(key);
                return Task.FromResult<EffectOutcome<Guid>>(new EffectOutcome<Guid>.Unknown(job.Payload.GetString()));
            });
            lock (seen) seen.Add(result.ToString());
        }, new() { Failed = (job, error) =>
        {
            if (error is EffectUnknownException { Key: var key, Receipt: { } receipt })
                lock (seen) seen.AddRange([key, receipt]);
        } }, stop.Token);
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
    else if (args[1] == "unreported")
    {
        InvalidDataException application = new();
        ObjectDisposedException logger = new(nameof(WorkOptions.Failed));
        string? reported = null;
        try
        {
            await engine.WorkAsync(Receipts(), (_, _) => Task.FromException(application), new()
            {
                Failed = (job, error) =>
                {
                    reported = job.Id;
                    throw error == application ? logger : error;
                },
            });
        }
        catch (AggregateException error) when (error.InnerExceptions is [var first, var second] && first == application && second == logger && reported is { } id)
        {
            seen.Add(id);
        }
    }
    else
    {
        using CancellationTokenSource stop = new();
        TaskCompletionSource stopped = new();
        SafeWaitHandle? kept = null;
        string? interrupted = null;
        WorkOptions options = new()
        {
            Slots = (ushort)(args[1] == "work" ? 4 : 1),
            Timeout = TimeSpan.FromMinutes(2),
            Failed = (_, error) => throw error,
        };
        Task working = engine.WorkAsync(Receipts(), async (job, cancelled) =>
        {
            switch (job.Payload.ValueKind is JsonValueKind.Array ? "stop" : job.Payload.GetString())
            {
                case "stop": stop.Cancel(); stopped.SetResult(); return Outcome.Completed;
                case "ignore": await stopped.Task; return Outcome.Completed;
                case "keep": kept = cancelled.WaitHandle.SafeWaitHandle; return Outcome.Completed;
                default:
                    try { await stopped.Task.WaitAsync(cancelled); }
                    catch (OperationCanceledException) when (cancelled.IsCancellationRequested)
                    {
                        interrupted = job.Id;
                        throw;
                    }
                    return Outcome.Completed;
            }
        }, options, stop.Token);
        try
        {
            await working;
        }
        catch (EngineException error) when (args[1] == "unreadable" && error.InnerException is JsonException && interrupted is { } id)
        {
            seen.Add(id);
        }
        if (kept is { IsClosed: false }) seen.Add("an open wait handle");
    }
}
catch (ResourceException error) when (args[1] == "fixture")
{
    seen.Add(JsonSerializer.Serialize(new { error.App, Faults = error.Faults.Select(fault => new { fault.Variable, fault.Value }) }));
}
catch (FixtureException error) when (args[1] == "fixture")
{
    seen.Add(JsonSerializer.Serialize(new { error.Code, error.Detail }));
}

Console.WriteLine(JsonSerializer.Serialize(seen));

static QueueReceiverConnection Receipts() => new("postgres", "postgresql://direct", "postgresql://pool", "receipts", false);

internal sealed record Order(string Card);

internal sealed class Changes(List<string> seen) : IProgress<Zirbana.Operations.Progress>
{
    public void Report(Zirbana.Operations.Progress change)
    {
        if (change is Zirbana.Operations.ProgressRunEvent entry) seen.Add(entry.Sequence.ToString());
    }
}

internal sealed class Interrupt(CancellationTokenSource stop) : IProgress<Zirbana.Operations.Progress>
{
    public void Report(Zirbana.Operations.Progress change)
    {
        if (change is Zirbana.Operations.ProgressRun)
        {
            stop.Cancel();
            stop.Token.ThrowIfCancellationRequested();
        }
    }
}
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
emit({{"jsonrpc": "2.0", "id": 1, **{answer!r}}})
read()
"""

# --- [TESTS] ----------------------------------------------------------------------------


@pytest.mark.parametrize("replied", [True, False])
def test_cancellation_preserves_an_accepted_run_receipt(exchange: Callable[[str, str], tuple[list[str], list[Any]]], *, replied: bool) -> None:
    """Interrupt the client when the run starts and collect the receipt the engine already issued."""
    run_id = str(uuid4())
    seen, _ = exchange(
        "detach",
        f"""\
        signal.pthread_sigmask(signal.SIG_BLOCK, [signal.SIGTERM])
        read()
        run = {{"id": {run_id!r}, "environment": "local"}}
        if {replied}:
            emit({{"status": "completed", "result": {{"kind": "receipt", "value": run}}}})
        print("\\x1e" + json.dumps({{"kind": "run", **run}}), file=sys.stderr, flush=True)
        signal.sigwait([signal.SIGTERM])
        """,
    )

    if replied:
        assert seen == [run_id]
    else:
        (recovery,) = seen
        assert json.loads(recovery) == {"id": run_id, "environment": "local", "after": None}


@pytest.mark.parametrize(
    ("answer", "seen"),
    [
        pytest.param({"result": {"handle": 1, "values": VALUES}}, {"Database": VALUES["DATABASE"], "Port": int(VALUES["PORT"])}, id="read"),
        pytest.param(
            {"result": {"handle": 1, "values": VALUES | {"PORT": "0"}}},
            {"App": "shop", "Faults": [{"Variable": "ZIRBANA_DB_PORT", "Value": "0"}]},
            id="malformed",
        ),
        pytest.param({"error": {"code": -32603, "message": "no image for postgres"}}, {"Code": -32603, "Detail": None}, id="refused"),
        pytest.param(
            {"error": {"code": -32602, "message": "invalid parameters", "data": "request.postgres.extensions"}},
            {"Code": -32602, "Detail": "request.postgres.extensions"},
            id="invalid-request",
        ),
    ],
)
def test_a_leased_database_is_given_back_however_its_scope_ends(
    exchange: Callable[[str, str], tuple[list[str], list[Any]]], answer: dict[str, Any], seen: dict[str, Any]
) -> None:
    """Ask for what the resource declares, and close the session after a read, a malformed value and a refusal."""
    (message,), received = exchange("fixture", LEASE.format(answer=answer))

    assert json.loads(message) == seen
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

    def delivery(answer: Any) -> str:
        if answer == "shutdown":
            return ""
        match tuple(answer.values()):
            case ({"delivery": str(token)},):
                return token
            case _:
                pytest.fail(f"Unaddressed worker reply {answer!r}")

    run = subprocess.run(("dotnet", client, tmp_path, "contract", ROOT / "tests/sdks/jobs.json"), stdin=subprocess.DEVNULL, capture_output=True, check=True, timeout=40)
    opening, *answers = [json.loads(line) for line in (tmp_path / "answers").read_text(encoding="utf-8").splitlines()]
    turns = [turn["worker"] for turn in row["turns"] if turn["worker"]]
    assert json.loads(run.stdout) == {
        "failed": row.get("fails", False),
        "failures": [
            {"id": answer["id"], "outcome": answer["outcome"], "reason": CONTRACT["failure"]}
            for turn in turns
            for answer in turn
            if "outcome" in answer and answer["outcome"] in raised
        ],
        "cancellations": len(row.get("reasons", [])),
        "effects": row.get("effects", []),
        "results": row.get("results", []),
    }
    assert opening == [{"protocol": PROTOCOL, **CONTRACT["opening"]}]
    assert [sorted(turn, key=delivery) for turn in answers] == [sorted(map(stated, turn), key=delivery) for turn in turns]


@pytest.mark.parametrize(
    ("opening", "fault"),
    [
        pytest.param({}, {"sequence": 2**64 - 1}, id="gap"),
        pytest.param({}, {"id": str(uuid4())}, id="run"),
        pytest.param({}, {"environment": str(uuid4())}, id="environment"),
        pytest.param({}, {"phase": None}, id="missing-phase"),
        pytest.param({}, {"attempt": 0}, id="unstarted-attempt"),
        pytest.param({"environment": str(uuid4())}, {}, id="redirect-before-first-event"),
    ],
)
def test_lost_follow_keeps_the_contiguous_prefix(
    exchange: Callable[[str, str], tuple[list[str], list[Any]]], opening: dict[str, str], fault: dict[str, Any]
) -> None:
    """A discontinuity ends delivery even if another event from the original run follows."""
    seen, (request,) = exchange(
        "follow",
        f"""\
        request = json.loads(read())
        run = {{"id": request["id"], "environment": "local"}}
        first = {{"kind": "runEvent", **run, "address": "app:shop", "attempt": 1, "at": "2026-12-26T12:00:00Z",
                 "sequence": request["after"] + 1, "phase": {{"status": "waiting", "needs": [], "retryIn": None}}}}
        following = {{**first, "sequence": first["sequence"] + 1}}
        for event in ({{"kind": "run", **run, **{opening!r}}}, first, following | {fault!r}, following):
            print("\\x1e" + json.dumps(event), file=sys.stderr)
        """,
    )
    sequence = request["after"] + 1
    expected = [{**request, "environment": None}] if opening else [sequence, {**request, "environment": "local", "after": sequence}]
    assert [json.loads(value) for value in seen] == expected


@pytest.mark.parametrize(
    ("subject", "reply"),
    [
        pytest.param("replay", {"result": {"reserved": 7}}, id="stale-step"),
        pytest.param("signal", {"result": {"signal": {"reserved": 7}}}, id="stale-signal"),
        pytest.param("sleep", {"result": False}, id="unfinished-sleep"),
        pytest.param("replay", {}, id="missing-step"),
        pytest.param("replay", {"step": str(uuid4()), "result": 7}, id="ambiguous-step"),
    ],
)
def test_caught_result_decode_failure_blocks_completion(exchange: Callable[[str, str], tuple[list[str], list[Any]]], subject: str, reply: dict[str, Any]) -> None:
    """Report a stale result to the engine even when the handler catches its decode error."""
    seen, received = exchange(
        subject,
        f"""\
        read()
        deliver("sale")
        ask = json.loads(read())["ask"]
        emit({{"recorded": {{"delivery": ask["delivery"], "request": ask["request"], **{reply!r}}}}})
        while "complete" not in json.loads(read()):
            pass
        emit("shutdown")
        """,
    )

    _, opening, failure, completion = received
    assert seen == [completion["complete"]["id"]]
    assert failure["failed"].items() >= {name: opening["ask"][name] for name in ("delivery", "request")}.items()


@pytest.mark.parametrize("outcome", ["confirmed", "lost", "draining", "recovered", "lookup-failed"])
def test_a_charge_interrupted_during_lookup_or_recording(exchange: Callable[[str, str], tuple[list[str], list[Any]]], outcome: str) -> None:
    """After dispatch collect the recorded result or the pending receipt. Draining during lookup prevents dispatch."""
    key, receipt, charge = (str(uuid4()) for _ in range(3))
    reservation = {"key": key, "unknown": outcome in {"draining", "recovered", "lookup-failed"}}
    if outcome in {"recovered", "lookup-failed"}:
        reservation["receipt"] = receipt
    payload = {"recovered": charge, "lookup-failed": {"other": charge}}.get(outcome, receipt)
    seen, received = exchange(
        "charge",
        f"""\
        read()
        deliver("sale", {payload!r})
        ask = json.loads(read())["ask"]
        address = {{name: ask[name] for name in ("delivery", "request")}}
        emit({{"recorded": {{**address, "step": {key!r}, "effect": {reservation!r}}}}})
        while "complete" not in (message := json.loads(read())):
            if "ask" in message:
                emit({{"recorded": {{**address, "result": {charge!r}}}}} if {outcome in {"confirmed", "recovered"}} else {{"cancel": {{"delivery": address["delivery"], "reason": "lost"}}}})
        emit("shutdown")
        """,
    )

    assert seen == {"confirmed": [key, charge], "lost": [key, key, receipt], "draining": [], "recovered": [charge], "lookup-failed": [key, receipt]}[outcome]
    sent = {**received[1]["ask"], "receipt": receipt}
    writes = [message["ask"] for message in received[2:] if "ask" in message]
    assert writes == {"confirmed": [sent], "lost": [sent], "recovered": [{**sent, "result": charge}]}.get(outcome, [])
    decoded = [message["decoded"] for message in received[2:] if "decoded" in message]
    address = {name: sent[name] for name in ("delivery", "request")}
    assert decoded == ([address] if outcome in {"confirmed", "recovered"} else [])


def test_a_settled_job_leaves_no_wait_handle_open(exchange: Callable[[str, str], tuple[list[str], list[Any]]]) -> None:
    """Read the wait handle of a handler's token, and look at it once the worker has ended."""
    seen, _ = exchange("work", 'read()\ndeliver("keep")\nread()\ndeliver("stop")\nread()\nread()\nemit("shutdown")\nread()\n')

    assert seen == []


def test_an_error_nobody_can_report_ends_the_worker(exchange: Callable[[str, str], tuple[list[str], list[Any]]]) -> None:
    """Throw from a handler and from the report of it, and leave the delivery to the engine."""
    delivery = str(uuid4())
    seen, received = exchange("unreported", f"read()\ndeliver({delivery!r})\nread()\n")

    assert seen == [delivery]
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
def test_an_unreadable_line_ends_the_worker_and_cancels_the_delivery(exchange: Callable[[str, str], tuple[list[str], list[Any]]], line: str) -> None:
    """Write a line of another protocol version while a handler runs, and end that handler with the worker."""
    delivery = str(uuid4())
    seen, _ = exchange(
        "unreadable",
        f"""\
        read()
        deliver({delivery!r})
        print({line!r}, flush=True)
        while read():
            pass
        """,
    )

    assert seen == [delivery]


@pytest.mark.parametrize(
    ("subject", "payload", "seen", "opened"),
    [
        pytest.param("decode", {"card": "4242"}, ["7 4242"], {}, id="typed"),
        pytest.param("decode", ["4242"], ["wait"], {}, id="another-type"),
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
    work = {"id": "wait", "delivery": str(uuid4()), "attempt": 1, "enqueued": "2026-12-23T08:00:00Z", "position": 7, "headers": {}, "payload": payload}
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
    completion = received[1]["complete"]
    outcome = completion["outcome"]
    match outcome:
        case {"retry": {"reason": str(reason), **retry}, **other} if reason:
            outcome = {**other, "retry": {**retry, "reason": {"failure": True}}}
        case str():
            pass
        case _:
            pytest.fail(f"Unexpected settlement {outcome!r}")
    expected = CONTRACT["outcomes"]["failed" if isinstance(payload, list) else "completed"]
    assert (completion["id"], completion["delivery"], outcome) == (work["id"], work["delivery"], expected)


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
                answer = {"result": call["result"]} if "result" in call else {"step": str(call["request"])}
                emit({"recorded": {"delivery": call["delivery"], "request": call["request"], **answer}})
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
