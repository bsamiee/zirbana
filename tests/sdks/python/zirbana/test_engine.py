"""Put a shell in the engine's place, under a program of every SDK and under Python fixtures."""

import asyncio
from collections.abc import Callable
from concurrent.futures import ThreadPoolExecutor
from contextlib import AbstractContextManager, suppress
from functools import cache
from itertools import product
import json
from multiprocessing import get_context
import os
from pathlib import Path
import shutil
import signal
import subprocess
import sys
from uuid import UUID, uuid4
import warnings
import pytest
from zirbana import postgres, queue
from zirbana.connections import App, Endpoint, Fixture, Program, RelationalDatabase, Unconnected
from zirbana.engine import Engine, OperationError
from zirbana.operations import (
    APPLY,
    Database,
    DeadLetter,
    Operation,
    OperationResultCompleted,
    Progress,
    ProgressRunEvent,
    QUEUE_DEAD,
    QUEUE_REPLAY,
    QueueReport,
    RUN_CANCEL,
    RUN_FOLLOW,
    RUN_RESUME,
    RunFollowInput,
    RunReport,
    TELEMETRY_ALERT,
)
from zirbana.testing import fixture, FixtureError

# --- [VALUES] ---------------------------------------------------------------------------

ROOT = Path(__file__).resolve().parents[4]

ENGINE = '#!/bin/sh\ncase "$1" in --progress) exec /bin/sh invoke "$@" ;; esac\nexec /bin/sh "$@"\n'

PYTHON = """\
import asyncio
import json
from subprocess import TimeoutExpired
import sys
from zirbana.engine import Engine

folder, operation, *arguments = sys.argv[1:]
engine = Engine(directory=folder, environment={"MODE": "production"})


async def start():
    process = await engine.start_async(*arguments)
    return await process.wait()


match operation:
    case "replay":
        from zirbana.operations import QUEUE_DEAD, QUEUE_REPLAY
        async def replay():
            address, environment, key = arguments
            found = await engine.invoke(QUEUE_DEAD, {"address": address, "environment": environment, "key": key})
            if found["status"] == "failed":
                return found["failure"]["message"]
            (entry,) = found["result"]["databases"]
            (letter,) = entry["result"]
            result = await engine.invoke(QUEUE_REPLAY, {
                "address": address, "environment": environment, "database": entry["database"], "job": letter["id"], "finished": letter["finished"],
            })
            if result["status"] == "completed" and result["result"]["databases"][0]["result"] == "key_in_use":
                print(letter["id"])
        sys.exit(asyncio.run(replay()))
    case "apply":
        from zirbana.engine import OperationError
        from zirbana.operations import APPLY, RUN_FOLLOW
        async def change(event):
            if event.get("phase", {}).get("status") == "waiting":
                print(json.dumps([*event["phase"]["needs"]]))
        async def deploy():
            receipt = await engine.invoke(APPLY, {"detach": True}, on_progress=change)
            run = receipt["result"]["value"]
            try:
                return await engine.invoke(RUN_FOLLOW, {**run, "id": run["id"].upper(), "after": int(arguments[0])}, on_progress=change)
            except OperationError as error:
                return await engine.invoke(RUN_FOLLOW, error.follow)
        failure = asyncio.run(deploy())["result"]["status"]["failure"]
        print(json.dumps([failure["class"], failure["partial"]["value"]["backend"], failure["diagnostics"][0]["position"]]))
        sys.exit()
    case "config":
        from zirbana.operations import CONFIG
        async def repeat():
            evaluated = await engine.invoke(CONFIG, {})
            return await engine.invoke(CONFIG, {}, definition=evaluated["result"])
        print(asyncio.run(repeat())["result"]["backend"])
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
    const { OperationError } = await import('zirbana/engine');
    const onProgress = async event => {
        if (event.phase?.status === 'waiting') console.log(JSON.stringify(Object.keys(event.phase.needs)));
    };
    const { result } = await engine.invoke('apply', { detach: true }, { onProgress });
    const id = result.value.id.replaceAll('-', '').toUpperCase();
    const follow = await engine.invoke('run follow', { ...result.value, id, after: BigInt(rest[0]) }, { onProgress }).catch(error => {
        if (!(error instanceof OperationError)) throw error;
        return engine.invoke('run follow', error.follow);
    });
    const { failure } = follow.result.status;
    console.log(JSON.stringify([failure.class, failure.partial.value.backend, failure.diagnostics[0].position]));
} else if (operation === 'replay') {
    const [address, environment, key] = rest;
    const found = await engine.invoke('queue dead', { address, environment, key });
    if (found.status === 'failed') throw new Error(found.failure.message);
    const [{ database, result: [{ id, finished }] }] = found.result.databases;
    const replay = await engine.invoke('queue replay', { address, environment, database, job: id, finished });
    if (replay.status === 'completed' && replay.result.databases[0].result === 'key_in_use') console.log(id);
} else if (operation === 'config') {
    const evaluated = await engine.invoke('config', {});
    const repeated = await engine.invoke('config', {}, { definition: evaluated.result });
    console.log(repeated.result.backend);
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
using System.Text.Json;
using Zirbana;
using Zirbana.Operations;

Engine engine = new() { Directory = args[0], Environment = new Dictionary<string, string> { ["MODE"] = "production" } };
if (args[1] == "replay")
{
    QueueDeadInput query = new() { Address = args[2], Environment = args[3], Key = args[4] };
    var found = await engine.InvokeAsync(Requests.QueueDead, query);
    if (found is not OperationResultCompleted<QueueReport<IReadOnlyList<DeadLetter>>> { Result.Databases: [{ Database: var database, Result: [var letter] }] }) return 1;
    var replay = await engine.InvokeAsync(Requests.QueueReplay, new()
    {
        Address = query.Address, Environment = query.Environment, Database = database, Job = letter.Id, Finished = letter.Finished,
    });
    if (replay is OperationResultCompleted<QueueReport<Replay>> { Result.Databases: [{ Result: Replay.KeyInUse }] }) Console.WriteLine(letter.Id);
    return 0;
}
if (args[1] == "apply")
{
    Changes changes = new();
    var outcome = await engine.InvokeAsync(Requests.Apply, new() { Detach = true }, changes);
    if (outcome is not OperationResultCompleted<ApplyReport> { Result: ApplyReportReceipt { Value: var run } }) return 1;
    try
    {
        await engine.InvokeAsync(Requests.RunFollow, new() { Id = run.Id, Environment = run.Environment, After = ulong.Parse(args[2]) }, changes);
    }
    catch (OperationException error) when (error.Follow is { } follow)
    {
        var next = await engine.InvokeAsync(Requests.RunFollow, follow);
        if (next is OperationResultCompleted<RunReport> { Result.Status: RunStateFailed { Failure: { Class: var kind, Partial: ApplyReportPartialPlan { Value: PlanLocal plan }, Diagnostics: [{ Position: Position position }] } } })
        {
            Console.WriteLine(JsonSerializer.Serialize(new object[] { kind.ToString().ToLowerInvariant(), plan.Backend, new { file = position.File, line = position.Line } }));
        }
    }
    return 0;
}
if (args[1] == "config")
{
    if (await engine.InvokeAsync(Requests.Config, new()) is not OperationResultCompleted<Backend> { Result: var definition }) return 1;
    if (await engine.InvokeAsync(Requests.Config, new(), definition: definition) is OperationResultCompleted<Backend> { Result: var repeated }) Console.WriteLine(repeated.Backend2);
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
        if (change is ProgressRunEvent { Phase: PhaseWaiting wait }) Console.WriteLine(JsonSerializer.Serialize(wait.Needs.Keys));
        if (change is ProgressChange { Phase: PhaseWaiting pending }) Console.WriteLine(JsonSerializer.Serialize(pending.Needs.Keys));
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


DATABASE = {"HOST": "127.0.0.1", "PORT": "5432", "USER": "owner", "PASSWORD": "hush", "DATABASE": "studio", "URL": "hush", "POOL_URL": "hush", "READ_URL": "hush", "TLS": "false"}
LEASE = {"resources": [{"key": "resource", "request": {"postgres": {}}}], "instance": "shared"}
UNAVAILABLE = {"code": -32603, "message": "database unavailable"}
INVALID_HANDLE = {"code": -32602, "message": "Invalid params", "data": "handle"}


def leased(request: int, handle: int = 19, **parts: object) -> str:
    """Return the shell command that answers with one database, or with the parts given."""
    return reply(request, result={"handle": handle, "values": {"resources": {"resource": DATABASE}, "variables": {}, **parts}})


def noted(folder: Path, *turns: str) -> tuple[Engine, Callable[[], list[object]]]:
    """Script the replies of an engine that notes each request, and return it with a reader of the notes."""
    note = """printf '%s\n' "$line" >>requests"""
    engine = scripted(folder, *(f"read -r line && {note}\n{turn}" for turn in turns), "cat >>requests")
    return engine, lambda: [json.loads(line)["params"] for line in (folder / "requests").read_text(encoding="utf-8").splitlines()]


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


@pytest.fixture
def waiting() -> ProgressRunEvent:
    """A dependency still missing, in text with Unicode line separators, after an event sequence beyond JavaScript's safe integers."""
    return {
        "kind": "runEvent",
        "id": "bd29c09b-e029-4809-8da6-67044b012aba",
        "environment": "local",
        "attempt": 1,
        "at": "2026-12-26T12:00:00Z",
        "sequence": 2**64 - 2,
        "address": "app:shop",
        "phase": {"status": "waiting", "needs": {"machine:web": {"values": ["address"]}, "one\u2028two\u2029three": "success"}, "retryIn": None},
    }


# --- [TESTS] ----------------------------------------------------------------------------


@pytest.mark.parametrize("operation", [RUN_FOLLOW, RUN_CANCEL, RUN_RESUME])
def test_lost_reply_keeps_the_dispatched_run(tmp_path: Path, waiting: ProgressRunEvent, operation: Operation[RunFollowInput, RunReport]) -> None:
    """Resume the same run even before the first notification or a complete reply."""
    request: RunFollowInput = {"id": waiting["id"]}
    engine = scripted(tmp_path, "cat >follow", """echo '{"status":"completed"}'""")
    with pytest.raises(OperationError) as lost:
        asyncio.run(engine.invoke(operation, request))

    request["after"] = waiting["sequence"]
    assert lost.value.follow == json.loads((tmp_path / "follow").read_bytes())


def test_missing_event_preserves_the_delivered_prefix(tmp_path: Path, waiting: ProgressRunEvent) -> None:
    """Events behind a gap still arrive, and the run is followed from before it. A callback can edit its notification meanwhile."""
    request: RunFollowInput = {"id": waiting["id"], "after": waiting["sequence"] - 3}
    first = {**waiting, "sequence": waiting["sequence"] - 2}
    engine = scripted(tmp_path, "cat >/dev/null", f"printf '\\036%s\\n' '{json.dumps(first)}' '{json.dumps(waiting)}' >&2")
    seen: list[int] = []

    def consume(event: Progress) -> None:
        if event["kind"] == "runEvent":
            seen.append(event["sequence"])
            event["sequence"] += 1

    with pytest.raises(OperationError) as lost:
        asyncio.run(engine.invoke(RUN_FOLLOW, request, on_progress=consume))

    assert (seen, lost.value.follow) == ([first["sequence"], waiting["sequence"]], {"id": waiting["id"], "after": first["sequence"]})


def test_progress_gap_does_not_hide_an_accepted_submission(tmp_path: Path, waiting: ProgressRunEvent) -> None:
    """Keep the run receipt even when a progress frame was cut short."""
    run = {"id": waiting["id"], "environment": waiting["environment"]}
    receipt = {"kind": "receipt", "value": run}
    engine = scripted(tmp_path, "cat >/dev/null", "printf '\\036{\\n' >&2", f"echo '{json.dumps({'status': 'completed', 'result': receipt})}'")
    seen: list[Progress] = []
    result = asyncio.run(engine.invoke(APPLY, {"detach": True}, on_progress=seen.append))

    assert (result, seen) == ({"status": "completed", "result": receipt}, [])


def test_retry_progress_keeps_the_alert_report(tmp_path: Path, waiting: ProgressRunEvent) -> None:
    """Retrying a pending Slack delivery can accompany an empty alert report."""
    retry = {"kind": "resend", "receiver": "ops", "delivery": waiting["id"], "occurrence": waiting["at"], "part": waiting["attempt"]}
    answer = {"status": "completed", "result": []}
    engine = scripted(tmp_path, "cat >/dev/null", f"printf '\\036%s\\n' '{json.dumps(retry)}' >&2", f"echo '{json.dumps(answer)}'")
    seen: list[Progress] = []
    result = asyncio.run(engine.invoke(TELEMETRY_ALERT, {"environment": "production"}, on_progress=seen.append))

    assert (result, seen) == (answer, [retry])


@pytest.mark.parametrize("language", PROGRAMS)
def test_replay_identifies_the_blocked_occurrence(call: Callable[..., tuple[int, str, str]], tmp_path: Path, language: str) -> None:
    """Replay the failure found by key once and report the job blocked by a newer reservation."""
    (tmp_path / "invoke").write_text('cat >>"$5"\ncat "$5.json"\n', encoding="utf-8")
    target = {"address": "app:shop/queue:receipts", "environment": "production"}
    database: Database = {"instance": "primary", "name": "orders"}
    job, key = uuid4(), "A-1"
    letter: DeadLetter = {
        "id": str(job),
        "key": key,
        "cause": "failed",
        "attempt": 1,
        "headers": {},
        "payload": {"order": key},
        "enqueued": "2026-12-26T12:00:00Z",
        "finished": "2026-12-26T12:00:01.123456Z",
    }

    def report[Input, T](operation: Operation[Input, QueueReport[T]], result: T) -> Path:
        request = tmp_path / operation.name
        answer: OperationResultCompleted[QueueReport[T]] = {"status": "completed", "result": {"address": target["address"], "databases": [{"database": database, "result": result}]}}
        request.with_suffix(".json").write_text(json.dumps(answer), encoding="utf-8")
        return request

    dead = report(QUEUE_DEAD, [letter])
    retry = report(QUEUE_REPLAY, "key_in_use")
    status, blocked, errors = call(language, "replay", tmp_path, target["address"], target["environment"], key)
    assert (status, [UUID(line) for line in blocked.splitlines()]) == (0, [job]), errors
    query, replay = (json.loads(request.read_bytes()) for request in (dead, retry))
    assert (query, replay) == ({**target, "key": key}, {**target, "database": database, "job": str(job), "finished": letter["finished"]})


@pytest.mark.parametrize("language", PROGRAMS)
def test_an_evaluated_definition_is_the_definition_of_a_later_call(call: Callable[..., tuple[int, str, str]], tmp_path: Path, language: str) -> None:
    """Pass the document behind the arguments of the call, with nothing of it lost in the types of the language."""
    local = {"containers": [], "daemons": [], "docker": {}, "instances": [], "overrides": [], "postgres": {}, "selfHosted": [], "volumes": []}
    document = {"schema": "0.0.0", "backend": "studio", "timeout": "90s", "apps": [], "environments": [], "hosted": [], "local": local, "registries": {"registry.lan": {"authority": "root"}}, "secrets": {}}
    (tmp_path / "invoke").write_text("cat >>calls; echo >>calls; cat answer\n", encoding="utf-8")
    (tmp_path / "answer").write_text(json.dumps({"status": "completed", "result": document}), encoding="utf-8")
    answer = call(language, "config", tmp_path)

    assert answer == (0, "studio\n", "")
    first, second, passed = (json.loads(line) for line in (tmp_path / "calls").read_text(encoding="utf-8").splitlines())
    assert (first, second, {**passed, "local": local}) == ({}, {}, document)


@pytest.mark.parametrize(("language", "depth"), [*product(PROGRAMS, [0]), ("typescript", 10_000)])
def test_follow_after_disconnect_resumes_after_the_delivered_event(call: Callable[..., tuple[int, str, str]], tmp_path: Path, language: str, depth: int, waiting: ProgressRunEvent) -> None:
    """Recover at the last delivered event, also when progress before it could not be read."""
    (tmp_path / "invoke").write_text(
        r"""case "$5" in
    apply) cat >>submission; printf '\036%s\n' "$CHANGE" >&2; echo "$RECEIPT" ;;
    "run follow")
        case "$2" in
            json) cat >>follow; printf 'starting\n' >&2; printf '\036%s\n' "$RUN" "$EVENT" >&2 ;;
            none) cat >>resume; echo "$ANSWER" ;;
        esac ;;
esac
""",
        encoding="utf-8",
    )
    run = {"environment": waiting["environment"], "id": waiting["id"]}
    receipt = {"status": "completed", "result": {"kind": "receipt", "value": run}}
    plan = {"scope": "local", "backend": "shop", "environment": "local", "changes": None, "applications": {}, "instances": {}, "containers": [], "daemons": [], "exec": {}, "observed": None}
    position = {"file": "project.ts", "line": 18}
    diagnostic = {"message": "machine unavailable", "position": position, "related": []}
    failure = {"class": "retry", "message": "machine unavailable", "cancelled": False, "diagnostics": [diagnostic], "next": None, "partial": {"kind": "partialPlan", "value": plan}}
    later = {**waiting, "sequence": waiting["sequence"] + 1}
    stored = {key: value for key, value in later.items() if key not in {"kind", "id", "environment"}}
    report = {**run, "cursor": later["sequence"], "end": later["sequence"], "events": [stored], "supersedes": None, "updatedAt": waiting["at"], "status": {"state": "failed", "failure": failure}}
    after = waiting["sequence"] - 1
    answer = {"status": "completed", "result": report}
    change = {"kind": "change", "address": waiting["address"], "phase": {"status": "completed"}}
    frames = {"CHANGE": change, "RUN": {"kind": "run", **run}, "EVENT": waiting, "RECEIPT": receipt, "ANSWER": answer}
    payloads = {key: json.dumps(value, ensure_ascii=False) for key, value in frames.items()}
    payloads["CHANGE"] = "[" * depth + payloads["CHANGE"] + "]" * depth
    status, output, errors = call(language, "apply", tmp_path, str(after), **payloads)

    expected = [list(waiting["phase"].get("needs") or ()), [failure["class"], plan["backend"], position]]
    assert (status, [json.loads(line) for line in output.strip().split("\n")]) == (0, expected), errors
    submission, follow, resume = (json.loads((tmp_path / name).read_bytes()) for name in ("submission", "follow", "resume"))
    assert (submission, {**follow, "id": str(UUID(follow["id"]))}, resume) == ({"detach": True}, {**run, "after": after}, {**run, "after": waiting["sequence"]})


@pytest.mark.parametrize("language", PROGRAMS)
def test_a_call_follows_its_run_past_events_of_a_newer_engine(call: Callable[..., tuple[int, str, str]], tmp_path: Path, language: str, waiting: ProgressRunEvent) -> None:
    """Send a kind and a status no SDK names before an event of the run, lose the reply, and reconnect."""
    (tmp_path / "invoke").write_text(
        r"""case "$5" in
    apply) cat >submission; echo "$RECEIPT" ;;
    *) if [ -e follow ]; then cat >resume; echo "$ANSWER"; else cat >follow; printf '\036%s\n' "$RUN" "$KIND" "$STATUS" "$EVENT" >&2; fi ;;
esac
""",
        encoding="utf-8",
    )
    run = {"environment": waiting["environment"], "id": waiting["id"]}
    position = {"file": "project.ts", "line": 18}
    plan = {"scope": "local", "backend": "shop", "environment": "local", "changes": None, "applications": {}, "instances": {}, "containers": [], "daemons": [], "exec": {}, "observed": None}
    diagnostic = {"message": "machine unavailable", "position": position, "related": []}
    failure = {"class": "retry", "message": "machine unavailable", "cancelled": False, "diagnostics": [diagnostic], "next": None, "partial": {"kind": "partialPlan", "value": plan}}
    report = {**run, "cursor": waiting["sequence"], "end": waiting["sequence"], "events": [], "supersedes": None, "updatedAt": waiting["at"], "status": {"state": "failed", "failure": failure}}
    frames = {
        "RECEIPT": {"status": "completed", "result": {"kind": "receipt", "value": run}},
        "RUN": {"kind": "run", **run},
        "KIND": {"kind": str(uuid4()), "address": waiting["address"]},
        "STATUS": {"kind": "change", "address": waiting["address"], "phase": {"status": str(uuid4())}},
        "EVENT": waiting,
        "ANSWER": {"status": "completed", "result": report},
    }
    after = waiting["sequence"] - 1
    status, output, errors = call(language, "apply", tmp_path, str(after), **{name: json.dumps(frame, ensure_ascii=False) for name, frame in frames.items()})

    expected = [list(waiting["phase"].get("needs") or ()), [failure["class"], plan["backend"], position]]
    assert (status, [json.loads(line) for line in output.strip().split("\n")]) == (0, expected), errors
    follow, resume = (json.loads((tmp_path / name).read_bytes()) for name in ("follow", "resume"))
    assert ({**follow, "id": str(UUID(follow["id"]))}, resume) == ({**run, "after": after}, {**run, "after": waiting["sequence"]})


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
    command = "exec 3>held 4<>stop; echo >&3; cat release 3>&- 4>&- & trap 'echo stopping >&2; echo applied >record; exit 1' TERM; read -r line <&4"
    held, release = tmp_path / "held", tmp_path / "release"
    os.mkfifo(held)
    os.mkfifo(release)
    os.mkfifo(tmp_path / "stop")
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
    ("turns", "divisor", "outcome", "released"),
    [
        pytest.param([reply(1, error=UNAVAILABLE)], 1, pytest.raises(FixtureError, check=lambda error: (error.code, error.data) == (UNAVAILABLE["code"], None)), [], id="refused-fixture"),
        pytest.param([leased(1, resources={"resource": {**DATABASE, "PORT": "0"}}), reply(2, result=None)], 1, pytest.raises(LookupError), [{"handle": 19}], id="invalid-port"),
        pytest.param(
            [leased(1), reply(2, error=INVALID_HANDLE)],
            1,
            pytest.raises(FixtureError, check=lambda error: (error.code, error.data) == (INVALID_HANDLE["code"], INVALID_HANDLE["data"])),
            [{"handle": 19}],
            id="refused-release",
        ),
        pytest.param([leased(1), reply(2, result=None)], 0, pytest.raises(ZeroDivisionError), [{"handle": 19}], id="failing-test"),
        pytest.param([leased(1), reply(2, error=INVALID_HANDLE)], 0, pytest.raises(ZeroDivisionError), [{"handle": 19}], id="failing-test-and-refused-release"),
    ],
)
def test_a_failed_fixture_reports_its_cause_and_leaves_its_engine_to_the_next(tmp_path: Path, turns: list[str], divisor: int, outcome: AbstractContextManager[object], released: list[object]) -> None:
    """Fail once in a scripted engine, and lease again from the same one."""
    last = len(turns) + 1
    engine, requests = noted(tmp_path, *turns, leased(last, 20), reply(last + 1, result=None))
    with outcome, fixture(postgres(), engine=engine):
        divmod(1, divisor)
    with fixture(postgres(), engine=engine):
        pass

    assert requests() == [LEASE, *released, LEASE, {"handle": 20}]


@pytest.mark.parametrize(
    ("turns", "divisor", "outcome"),
    [
        pytest.param([f"exit {os.EX_UNAVAILABLE}"], 1, pytest.raises(subprocess.CalledProcessError, check=lambda error: error.returncode == os.EX_UNAVAILABLE), id="before-its-reply"),
        pytest.param([leased(1), f"exit {os.EX_TEMPFAIL}"], 1, pytest.raises(subprocess.CalledProcessError, check=lambda error: error.returncode == os.EX_TEMPFAIL), id="before-its-release"),
        pytest.param([f"{leased(1)}; exit {os.EX_TEMPFAIL}"], 0, pytest.raises(ZeroDivisionError), id="under-a-failing-test"),
    ],
)
def test_an_engine_that_ends_fails_its_fixture_by_its_status(tmp_path: Path, turns: list[str], divisor: int, outcome: AbstractContextManager[object]) -> None:
    """End the engine in the middle of an exchange."""
    engine, _ = noted(tmp_path, *turns)
    with outcome, fixture(postgres(), engine=engine):
        divmod(1, divisor)


def test_threads_and_tasks_share_one_engine_and_replace_one_that_died(tmp_path: Path) -> None:
    """Lease from many threads and tasks at once, and again after the engine was killed."""
    answer = json.dumps({"jsonrpc": "2.0", "id": 0, "result": {"handle": 19, "values": {"resources": {"resource": DATABASE}, "variables": {}}}}).replace('"id": 0', r'"id": \1')
    engine = scripted(tmp_path, "echo $$ >>started", rf"""exec sed -u 's/.*"id": \([0-9]*\).*/{answer}/'""")
    started = tmp_path / "started"

    def lease(_: int) -> int:
        with fixture(postgres(), engine=engine) as database, fixture(postgres(), engine=engine):
            return database.port

    async def lease_async() -> int:
        async with fixture(postgres(), engine=engine) as database:
            return database.port

    async def lease_together() -> list[int]:
        return await asyncio.gather(*(lease_async() for _ in range(50)))

    with ThreadPoolExecutor(20) as threads:
        ports = [*threads.map(lease, range(50)), *asyncio.run(lease_together())]
    (pid,) = map(int, started.read_text(encoding="utf-8").split())
    os.kill(pid, signal.SIGKILL)
    with suppress(subprocess.CalledProcessError):
        lease(0)
    lease(0)

    assert (set(ports), len(started.read_text(encoding="utf-8").split())) == ({5432}, 2)


def test_a_cancelled_test_stops_waiting_and_its_lease_is_released_once_it_is_there(tmp_path: Path) -> None:
    """Let a timeout pass before the engine answers, and lease again in the meantime."""
    engine, requests = noted(tmp_path, f"sleep 0.3; {leased(1)}", leased(2, 20), reply(3, result=None), reply(4, result=None))

    async def lease() -> None:
        with pytest.raises(TimeoutError):
            async with asyncio.timeout(0.05), fixture(postgres(), engine=engine):
                pass
        async with fixture(postgres(), engine=engine):
            pass

    asyncio.run(lease())

    assert requests()[2:] == [{"handle": 19}, {"handle": 20}]


def test_a_class_of_resources_becomes_an_instance_with_their_connections(tmp_path: Path) -> None:
    """Lease a queue in the database beside it on servers of their own, and take one of them down."""

    class Shop:
        db = postgres(extensions=["pg_trgm"])
        receipts = queue(database=db, message={"type": "object"})

    messages = {"STORE": "postgres", "URL": "hush", "POOL_URL": "hush", "NAME": "receipts", "TLS": "false"}
    engine, requests = noted(tmp_path, leased(1, resources={"db": DATABASE, "receipts": messages}), *(reply(turn, result=None) for turn in (2, 3, 4)))
    with pytest.raises(ValueError, check=lambda error: type(error) is ValueError), fixture(Shop.receipts, engine=engine):
        pass
    with fixture(Shop, engine=engine, instance="own") as (shop, controls):
        assert (shop.db.database, shop.receipts.name, shop.receipts.message) == ("studio", "receipts", {"type": "object"})
        controls.crash(shop.db)
        controls.start(shop.db)
        with pytest.raises(LookupError):
            controls.stop()

    entries = [{"key": "db", "request": {"postgres": {"extensions": ["pg_trgm"]}}}, {"key": "receipts", "request": {"queue": {"database": "db", "message": {"type": "object"}}}}]
    assert requests() == [
        {"resources": entries, "instance": "own"},
        {"handle": 19, "action": {"resource": "db", "operation": "crash"}},
        {"handle": 19, "action": {"resource": "db", "operation": "start"}},
        {"handle": 19},
    ]


def test_a_forked_child_leaves_the_lease_to_its_parent_and_takes_its_own(tmp_path: Path) -> None:
    """End a scope in a child that has none of its parent's threads, and lease there from an engine of its own."""
    engine, requests = noted(tmp_path, leased(1), reply(2, result=None))
    waiting = fixture(postgres(), engine=engine)

    def visit(inherited: AbstractContextManager[object]) -> None:
        with pytest.raises(RuntimeError):
            inherited.__exit__(None, None, None)
        with waiting:
            pass

    entered = fixture(postgres(), engine=engine)
    with entered, warnings.catch_warnings(action="ignore", category=DeprecationWarning):
        child = get_context("fork").Process(target=visit, args=(entered,))
        child.start()
        child.join(10)
        child.kill()

    assert (child.exitcode, requests()) == (0, [LEASE, LEASE, {"handle": 19}, {"handle": 19}])


def test_a_running_app_gives_its_connections_addresses_and_variables(tmp_path: Path) -> None:
    """Read what an app uses and runs under names Python can write, and crash a process that has no port."""
    program = Program("shop", {})

    class Resources:
        main_db = Fixture(key="mainDb", program=program, record=RelationalDatabase, variable="ZIRBANA_MAIN_DB", request={"postgres": {}})

    class Processes:
        web = Fixture(key="web", program=program, record=Endpoint)
        order_worker = Fixture(key="order-worker", program=program, record=Unconnected)

    address = {"HOST": "127.0.0.1", "PORT": "8080", "URL": "http://127.0.0.1:8080/", "PUBLIC_URL": "http://web.shop.f1.localhost:8080/"}
    environment = {"ZIRBANA_MAIN_DB_DATABASE": "studio"}
    answer = leased(1, resources={"mainDb": DATABASE}, processes={"web": address, "order-worker": {}}, variables=environment)
    engine, requests = noted(tmp_path, answer, reply(2, result=None), reply(3, result=None))

    async def visit() -> None:
        lease = fixture(App(app="shop", resources=Resources, processes=Processes), engine=engine)
        async with lease as api:
            assert (api.resources.main_db.database, api.processes.web.url, lease.variables) == ("studio", address["URL"], environment)
            await api.crash(api.processes.order_worker)

    asyncio.run(visit())

    assert requests() == [{"app": "shop", "instance": "shared"}, {"handle": 19, "action": {"process": "order-worker", "operation": "crash"}}, {"handle": 19}]


def test_a_missing_engine_requires_an_explicit_executable(tmp_path: Path) -> None:
    """Use the named engine even when another executable is first on the path."""
    (tmp_path / "zirbana").symlink_to(sys.executable)
    executable = scripted(tmp_path, f"exit {os.EX_TEMPFAIL}").executable
    environment = {**os.environ, "PATH": f"{tmp_path}{os.pathsep}{os.environ['PATH']}", "PYTHONPATH": str(ROOT / "sdks/python/zirbana/python")}
    client = """\
import sys
from zirbana.engine import Engine

try:
    Engine()
except FileNotFoundError:
    sys.exit(Engine(executable=sys.argv[1]).run().returncode)
"""
    result = subprocess.run((sys.executable, "-S", "-c", client, executable), cwd=tmp_path, env=environment, check=False)

    assert result.returncode == os.EX_TEMPFAIL
