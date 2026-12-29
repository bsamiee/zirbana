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
MESSAGES: Final = ROOT / "tests/sdks/messages.json"
PLAYED: Final = (*CONTRACT["served"], *CONTRACT["faulted"], *CONTRACT["asked"])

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
            var submitted = await engine.InvokeAsync(Zirbana.Operations.Requests.Apply, new() { Detach = true }, new Interrupt(stop), cancellationToken: stop.Token);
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
        Resource<RelationalDatabaseConnection> database = new("shop", "db", "ZIRBANA_DB", RelationalDatabaseConnection.Read, "{\\"postgres\\":{\\"extensions\\":[\\"pg_trgm\\"]}}");
        await using OwnFixture fixture = await engine.OwnFixtureAsync([database]);
        seen.Add(JsonSerializer.Serialize(new { fixture[database].Database, fixture[database].Port }));
        await fixture.CrashAsync();
    }
    else if (args[1] == "fixtures")
    {
        Resource<RelationalDatabaseConnection> database = new("shop", "db", "ZIRBANA_DB", RelationalDatabaseConnection.Read, "{\\"postgres\\":{}}");
        Process<EndpointConnection> web = new("shop", "web", "WEB", EndpointConnection.Read);
        Process<Unconnected> worker = new("shop", "worker", "WORKER", Unconnected.Read);
        using CancellationTokenSource timeout = new(TimeSpan.FromMilliseconds(50));
        try
        {
            await engine.FixtureAsync([database], timeout.Token);
        }
        catch (OperationCanceledException)
        {
            seen.Add("cancelled");
        }
        Task<Fixture>[] leasing = [.. Enumerable.Range(0, 20).Select(_ => new Engine { Executable = args[0] }.FixtureAsync([database]))];
        foreach (Fixture fixture in await Task.WhenAll(leasing)) await fixture.DisposeAsync();
        await using Fixture api = await engine.FixtureAsync(new BackendApp("shop"));
        seen.Add(api[web].Url);
        seen.Add(api[database].Database);
        seen.Add(api.Variables["ZIRBANA_DB_DATABASE"]);
        await api.CrashAsync(worker);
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
                string outcome = error switch { IOException => "failed", EngineException => "refused", EffectUnknownException => "uncertain", _ => throw error };
                failures.Enqueue(new { id = job.Id, outcome, reason = error.Message });
            },
        };
        Task working = new Engine { Directory = args[0], Executable = "node" }.WorkAsync(queue, async (job, cancelled) =>
        {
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
                    await AskAsync();
                    return word.TryGetProperty("returns", out JsonElement returned) ? returned : throw new IOException(failure);
                });
                results.Enqueue(result);
                return null;
            }

            if (word.ValueKind is JsonValueKind.Object && word.TryGetProperty("effect", out JsonElement charge))
            {
                async Task<EffectOutcome<JsonElement>> SupplyAsync(string call, params string?[] reserved)
                {
                    effects.Enqueue(string.Join(' ', reserved.Prepend(call).Where(static part => part is not null)));
                    await AskAsync();
                    JsonElement reply = word.GetProperty(call);
                    if (reply.ValueKind is JsonValueKind.String) return new EffectOutcome<JsonElement>.Absent();
                    string? receipt = reply.TryGetProperty("receipt", out JsonElement given) ? given.GetString() : null;
                    return reply.TryGetProperty("result", out JsonElement paid) ? new EffectOutcome<JsonElement>.Applied(paid, receipt) : new EffectOutcome<JsonElement>.Unknown(receipt);
                }

                results.Enqueue(await job.StepExternalAsync(charge.GetString()!, (key, receipt) => SupplyAsync("lookup", key, receipt), key => SupplyAsync("dispatch", key)));
                return null;
            }

            if (word.ValueKind is JsonValueKind.Object && word.TryGetProperty("sleep", out JsonElement duration))
            {
                try
                {
                    await job.SleepAsync(Span(duration));
                }
                catch (OperationCanceledException)
                {
                    Interlocked.Increment(ref cancellations);
                    throw;
                }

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

            async Task AskAsync()
            {
                foreach (JsonElement asked in word.TryGetProperty("asks", out JsonElement asks) ? asks.EnumerateArray() : default)
                {
                    await FollowAsync(asked, job, cancelled);
                }
            }
        }

        static TimeSpan Span(JsonElement text) => TimeSpan.FromMicroseconds(long.Parse(text.GetString()!.AsSpan()[..^2]));
    }
    else if (args[1] == "messages")
    {
        using JsonDocument tables = JsonDocument.Parse(File.ReadAllText(args[2]));
        foreach (JsonElement table in tables.RootElement.EnumerateArray())
        {
            QueueSenderConnection<JsonElement> sender = new(new("elsewhere", "", "", "uploads", false), table.GetProperty("schema").GetRawText());
            JsonElement[] payloads = [.. table.GetProperty("admitted").EnumerateArray(), .. table.GetProperty("refused").EnumerateArray().Select(static refused => refused.GetProperty("payload"))];
            foreach (JsonElement payload in payloads)
            {
                try { await sender.SendAsync(null!, payload); }
                catch (JsonException error) { seen.Add(error.Message); }
                catch (NotSupportedException) { seen.Add("admitted"); }
            }
        }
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
                new StreamConnection<Order>(new("postgres", "postgresql://direct", "postgresql://pool", "shop_events", "shop", false), "{\\"type\\":\\"object\\"}"), "thumbnails", handle, new() { From = InitialPosition.At(12), Json = JsonSerializerOptions.Web }, stop.Token)
            : engine.WorkAsync(
                new QueueReceiverConnection<Order>(Receipts()),
                handle,
                new() { Json = JsonSerializerOptions.Web, Failed = failed, Schedules = args[1] is "schedule" ? [new("0 4 * * * [Europe/Vienna]", "digest", MissedTimes.Skip), new("@hourly")] : [] },
                stop.Token));
    }
    else if (args[1] is "replay" or "signal")
    {
        await engine.WorkAsync(Receipts(), async (job, cancelled) =>
        {
            try
            {
                Task pending = args[1] switch
                {
                    "signal" => job.WaitAsync<int>("reserved", TimeSpan.FromMinutes(1)),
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
        await engine.WorkAsync(Receipts(), async (job, cancelled) =>
        {
            Guid result = await job.StepExternalAsync<Guid>("charge", (key, receipt) => throw new EffectUnknownException(job.Payload.GetProperty("other").GetString()!), key =>
            {
                lock (seen) seen.Add(key);
                return Task.FromResult<EffectOutcome<Guid>>(new EffectOutcome<Guid>.Unknown(job.Payload.GetString()));
            });
            lock (seen) seen.Add(result.ToString());
        }, new() { Failed = (job, error) =>
        {
            if (error is EffectUnknownException { Key: var key, Receipt: { } receipt })
                lock (seen) seen.AddRange([key, receipt]);
        } });
    }
    else if (args[1] is "diverge")
    {
        await engine.WorkAsync(Receipts(), async (job, cancelled) =>
        {
            await job.StepAsync("reserve", Task () => throw new InvalidOperationException("flush failed", new AggregateException(new UnreadStepsException())));
        }, new() { Failed = (job, _) => { lock (seen) seen.Add(job.Id); } });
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

internal sealed class UnreadStepsException : System.Data.Common.DbException
{
    public override string? SqlState => "JB004";
}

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
LEASED = {"result": {"handle": 7, "values": {"resources": {"db": VALUES}, "variables": {}}}}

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
import time

while line := read():
    request = json.loads(line)
    time.sleep({delay} if request["id"] == 1 else 0)
    emit({{"jsonrpc": "2.0", "id": request["id"], **{answers!r}.get(request["method"], {{"result": None}})}})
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
    ("answers", "seen", "asked"),
    [
        pytest.param({"acquire": LEASED}, {"Database": VALUES["DATABASE"], "Port": int(VALUES["PORT"])}, [{"handle": 7, "action": {"resource": "db", "operation": "crash"}}, {"handle": 7}], id="read"),
        pytest.param(
            {"acquire": LEASED, "perform": {"error": {"code": -32603, "message": "no such container"}}, "release": {"error": {"code": -32000, "message": "Docker is gone"}}},
            {"Code": -32603, "Detail": None},
            [{"handle": 7, "action": {"resource": "db", "operation": "crash"}}, {"handle": 7}],
            id="refused-crash-and-release",
        ),
        pytest.param(
            {"acquire": {"result": {"handle": 7, "values": {"resources": {"db": VALUES | {"PORT": "0"}}, "variables": {}}}}},
            {"App": "shop", "Faults": [{"Variable": "ZIRBANA_DB_PORT", "Value": "0"}]},
            [{"handle": 7}],
            id="malformed",
        ),
        pytest.param({"acquire": {"error": {"code": -32603, "message": "no image for postgres"}}}, {"Code": -32603, "Detail": None}, [], id="refused"),
        pytest.param(
            {"acquire": {"error": {"code": -32602, "message": "invalid parameters", "data": "resources[0].request.postgres.extensions"}}},
            {"Code": -32602, "Detail": "resources[0].request.postgres.extensions"},
            [],
            id="invalid-request",
        ),
    ],
)
def test_a_leased_database_is_given_back_however_its_scope_ends(
    exchange: Callable[[str, str], tuple[list[str], list[Any]]], answers: dict[str, Any], seen: dict[str, Any], asked: list[object]
) -> None:
    """Ask for what the resource declares, release it after a crash of its server, a malformed value and a refusal, and keep the first failure."""
    (*_, message), received = exchange("fixture", LEASE.format(answers=answers, delay=0))

    assert json.loads(message) == seen
    request = {"resources": [{"key": "db", "request": {"postgres": {"extensions": ["pg_trgm"]}}}], "instance": "own"}
    assert [line if line == "closed" else line["params"] for line in received] == [request, *asked, "closed"]


def test_fixtures_share_one_engine_and_a_cancelled_one_is_released_once_it_is_there(exchange: Callable[[str, str], tuple[list[str], list[Any]]]) -> None:
    """Cancel a wait, lease from many engines of one configuration at once, and run an app."""
    url = "http://127.0.0.1:8080/"
    processes = {"web": {"HOST": "127.0.0.1", "PORT": "8080", "URL": url, "PUBLIC_URL": url}, "worker": {}}
    values = {"resources": {"db": VALUES}, "processes": processes, "variables": {"ZIRBANA_DB_DATABASE": "variable"}}
    seen, received = exchange("fixtures", LEASE.format(answers={"acquire": {"result": {"handle": 7, "values": values}}}, delay=0.3))

    assert seen == ["cancelled", url, VALUES["DATABASE"], "variable"]
    asked = [request["params"] for request in received if request != "closed"]
    released = {"handle": 7}
    assert (asked.count(released), received.count("closed")) == (22, 1)
    assert asked[-3:] == [{"app": "shop", "instance": "shared"}, {"handle": 7, "action": {"process": "worker", "operation": "crash"}}, released]


def test_a_send_holds_a_payload_to_the_schema_every_language_reads(client: Path) -> None:
    """Refuse a payload with its path and reason before the store of the queue is looked at, which refuses the others."""
    tables = json.loads(MESSAGES.read_text(encoding="utf-8"))
    run = subprocess.run(("dotnet", client, "engine", "messages", MESSAGES), stdin=subprocess.DEVNULL, capture_output=True, check=True, timeout=40)

    refusals = [[f"Cannot send to uploads: payload{refused['path']}: {refused['reason']}" for refused in table["refused"]] for table in tables]
    assert json.loads(run.stdout) == [verdict for table, refused in zip(tables, refusals, strict=True) for verdict in ["admitted"] * len(table["admitted"]) + refused]


def test_a_send_tells_whole_numbers_by_their_digits(client: Path, tmp_path: Path) -> None:
    """Refuse a fraction that a double rounds away, and admit whole numbers with a point or an exponent."""
    tables = tmp_path / "messages.json"
    tables.write_text('[{"schema": {"type": "integer"}, "admitted": [1.0, 12.50e1, 1E+400, -0.0e-5], "refused": [{"payload": 9007199254740992.5}, {"payload": 125e-1}]}]', encoding="utf-8")
    run = subprocess.run(("dotnet", client, "engine", "messages", tables), stdin=subprocess.DEVNULL, capture_output=True, check=True, timeout=40)

    assert json.loads(run.stdout) == [*["admitted"] * 4, *["Cannot send to uploads: payload: expected integer, found number"] * 2]


@pytest.mark.parametrize("row", [pytest.param(row, id=row["name"]) for row in PLAYED])
def test_the_worker_keeps_the_contract(client: Path, tmp_path: Path, row: Mapping[str, Any]) -> None:
    """Follow the words of each payload, one list for each attempt."""
    (tmp_path / "internal").write_bytes((ROOT / "tests/sdks/engine.js").read_bytes())
    (tmp_path / "work.json").write_text(json.dumps(row), encoding="utf-8")
    messages = {"failed": CONTRACT["failure"], "refused": CONTRACT["failure"], "uncertain": CONTRACT["uncertain"]}
    raised = {name: f"{error}: {messages[name]}" for name, error in {"failed": "System.IO.IOException", "refused": "Zirbana.EngineException", "uncertain": "Zirbana.EffectUnknownException"}.items()}
    outcomes = CONTRACT["outcomes"] | {name: {"retry": {"reason": reason}} for name, reason in raised.items()}

    def stated(answer: Any) -> object:
        match answer:
            case {"outcome": outcome, **lease}:
                return {"complete": {**lease, "outcome": outcomes[outcome]}}
            case {"end": {"failure": {"reason": reason}, **call}}:
                return {"end": {**call, "failure": {"reason": raised.get(reason, reason)}}}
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
    jobs = {line["work"]["delivery"]: line["work"]["id"] for turn in row["turns"] for line in turn["engine"] if isinstance(line, dict) and "work" in line}
    assert json.loads(run.stdout) == {
        "failed": row.get("fails", False),
        "failures": [
            {"id": jobs[answer["delivery"]], "outcome": answer["outcome"], "reason": messages[answer["outcome"]]}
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


def test_a_run_is_followed_from_before_a_gap(exchange: Callable[[str, str], tuple[list[str], list[Any]]]) -> None:
    """Deliver the event behind the gap too, and keep the position of the one before it."""
    seen, (request,) = exchange(
        "follow",
        """\
        request = json.loads(read())
        run = {"id": request["id"], "environment": "local"}
        first = {"kind": "runEvent", **run, "address": "app:shop", "attempt": 1, "at": "2026-12-26T12:00:00Z",
                 "sequence": request["after"] + 1, "phase": {"status": "waiting", "needs": {}, "retryIn": None}}
        for event in ({"kind": "run", **run}, first, first | {"sequence": first["sequence"] + 2}):
            print("\\x1e" + json.dumps(event), file=sys.stderr)
        """,
    )
    sequence = request["after"] + 1
    assert [json.loads(value) for value in seen] == [sequence, sequence + 2, {**request, "environment": "local", "after": sequence}]


@pytest.mark.parametrize(
    ("subject", "reply"),
    [
        pytest.param("replay", {"recorded": {"reserved": 7}}, id="stale-step"),
        pytest.param("signal", {"recorded": {"signal": {"reserved": 7}}}, id="stale-signal"),
    ],
)
def test_caught_result_decode_failure_blocks_completion(exchange: Callable[[str, str], tuple[list[str], list[Any]]], subject: str, reply: dict[str, Any]) -> None:
    """Report a stale result to the engine even when the handler catches its decode error."""
    seen, received = exchange(
        subject,
        f"""\
        read()
        deliver("sale")
        call = json.loads(read())["call"]
        emit({{"answer": {{"delivery": call["delivery"], "request": call["request"], "value": {reply!r}}}}})
        while "complete" not in json.loads(read()):
            pass
        emit("shutdown")
        """,
    )

    _, opening, failure, completion = received
    assert seen == ["sale"]
    assert completion["complete"]["outcome"] == "completed"
    assert failure["end"].items() >= {name: opening["call"][name] for name in ("delivery", "request")}.items()
    assert "failure" in failure["end"]


def test_a_changed_workflow_is_told_by_its_state_under_the_error_of_an_orm(exchange: Callable[[str, str], tuple[list[str], list[Any]]]) -> None:
    """Fail a statement with an error that the app's driver wraps in its own."""
    seen, received = exchange(
        "diverge",
        """\
        read()
        deliver("sale")
        call = json.loads(read())["call"]
        emit({"answer": {"delivery": call["delivery"], "request": call["request"], "value": {"opened": {"key": "reserve", "unknown": False}}}})
        read()
        read()
        emit("shutdown")
        """,
    )

    assert seen == ["sale"]
    assert received[2]["end"]["failure"] == {"reason": "System.InvalidOperationException: flush failed", "code": "JB004"}


@pytest.mark.parametrize("outcome", ["confirmed", "lost", "lookup-failed"])
def test_a_charge_interrupted_during_lookup_or_recording(exchange: Callable[[str, str], tuple[list[str], list[Any]]], outcome: str) -> None:
    """Collect the result the engine recorded, or the key and latest receipt of a charge it could not record or find."""
    key, receipt, charge = (str(uuid4()) for _ in range(3))
    reservation = {"key": key, "unknown": outcome == "lookup-failed"} | ({"receipt": receipt} if outcome == "lookup-failed" else {})
    payload = {"other": charge} if outcome == "lookup-failed" else receipt
    seen, received = exchange(
        "charge",
        f"""\
        read()
        deliver("sale", {payload!r})
        call = json.loads(read())["call"]
        address = {{name: call[name] for name in ("delivery", "request")}}
        opened = {{"answer": {{**address, "value": {{"opened": {reservation!r}}}}}}}
        emit(opened)
        while "complete" not in (message := json.loads(read())):
            if "call" in message:
                recorded = {{"answer": {{**address, "value": {{"recorded": {charge!r}}}}}}} if {outcome == "confirmed"} else {{"revoke": {{"delivery": address["delivery"], "reason": "lost"}}}}
                emit(opened if message["call"]["action"] == "prepare" else recorded)
                if "revoke" in recorded and message["call"]["action"] != "prepare":
                    break
        emit("shutdown")
        """,
    )

    assert seen == {"confirmed": [key, charge], "lost": [key, key, receipt], "lookup-failed": [key, receipt]}[outcome]
    actions = [message["call"]["action"] for message in received[2:] if "call" in message]
    assert actions == ([] if outcome == "lookup-failed" else ["prepare", {"record": {"receipt": receipt}}])
    assert ["failure" in message["end"] for message in received[2:] if "end" in message] == {"confirmed": [False], "lost": [], "lookup-failed": [True]}[outcome]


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
            emit({"cancel": {"delivery": token, "reason": "timeout"}})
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
    assert {"complete": {"delivery": "deep", "outcome": "completed"}} in received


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
        pytest.param("subscribe", {"card": "4242"}, ["7 4242"], {"group": {"name": "shop/thumbnails", "from": {"at": 12}}, "message": {"type": "object"}}, id="record"),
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
    assert {name: stated[name] for stated in (opening["source"], opening["worker"]) for name in ("schedules", "group", "message") if name in stated} == opened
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
    assert (completion["delivery"], outcome) == (work["delivery"], expected)


def test_calls_run_side_by_side_and_name_the_step_around_them(exchange: Callable[[str, str], tuple[list[str], list[Any]]]) -> None:
    """Let one step wait for the other and take a step of its own, and refuse a sleep in the effect of a step."""
    seen, received = exchange(
        "together",
        """\
        read()
        deliver("a")
        while True:
            call = json.loads(read()).get("call")
            if call is None:
                continue
            match call["action"]:
                case {"record": {"result": result}}:
                    value = {"recorded": result}
                case {"open": {"operation": {"step": _}}}:
                    value = {"opened": {"key": str(call["request"]), "unknown": False}}
                case {"open": {"within": _}}:
                    emit({"refused": {"delivery": "a", "request": call["request"], "reason": "no sleep in an effect"}})
                    continue
                case _:
                    break
            emit({"answer": {"delivery": call["delivery"], "request": call["request"], "value": value}})
        emit({"revoke": {"delivery": "a", "reason": "suspended"}})
        emit("shutdown")
        read()
        """,
    )

    calls = [(line["call"]["request"], line["call"]["action"]) for line in received if isinstance(line, dict) and "call" in line]
    sleep = {"sleep": {"duration": "3600000000us"}}
    assert seen == ["nested", "passed", "no sleep in an effect"]
    assert [(request, action["open"].get("within"), action["open"]["operation"]) for request, action in calls if "open" in action] == [
        (1, None, {"step": {"name": "outer"}}),
        (2, None, {"step": {"name": "beside"}}),
        (3, 1, {"step": {"name": "inner"}}),
        (4, None, {"step": {"name": "mail"}}),
        (5, 4, sleep),
        (6, None, sleep),
    ]
    assert {request: action["record"]["result"] for request, action in calls if "record" in action} == {1: "nested", 2: "passed", 3: "nested", 4: None}
    assert received[-2:] == [{"call": {"delivery": "a", "request": 6, "action": {"open": {"operation": sleep}}}}, "closed"]
