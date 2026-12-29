"""Hold the worker to the exchanges every language shares, and to the cancellation and signals of its own program."""

import asyncio
from collections import UserList
from collections.abc import Callable, Mapping, Sequence
from contextlib import nullcontext, suppress
from dataclasses import replace
from datetime import timedelta
from functools import partial
import json
import math
from multiprocessing.reduction import ForkingPickler
import os
from pathlib import Path
import signal
from typing import Any, cast, Final, Literal, Never
from unittest.mock import AsyncMock, call, DEFAULT, MagicMock
from psycopg import adapters, AsyncConnection, AsyncTransaction, DatabaseError, Rollback
from psycopg.errors import AdminShutdown, UniqueViolation
from psycopg.types.json import Jsonb
import pytest
from zirbana import jobs
from zirbana.connections import QueueReceiver, QueueSender, Secret, Stream
from zirbana.engine import Engine, OperationError
from zirbana.jobs import CommitUnknownError, EffectApplied, EffectOutcome, EffectUnknown, EffectUnknownError, Failed, Handler, Job, PROTOCOL, Retry, Schedule, send, subscribe, work
from zirbana.operations import JsonValue

# --- [FIXTURES] -------------------------------------------------------------------------

SDKS: Final = Path(__file__).parents[2]
CONTRACT: Final[Mapping[str, Any]] = json.loads((SDKS / "jobs.json").read_text(encoding="utf-8"))
RAISED: Final = {"failed": f"ConnectionRefusedError: {CONTRACT['failure']}", "refused": f"RuntimeError: {CONTRACT['failure']}", "uncertain": f"zirbana.jobs.EffectUnknownError: {CONTRACT['uncertain']}"}
OUTCOMES: Final = {**CONTRACT["outcomes"], **{name: {"retry": {"reason": reason}} for name, reason in RAISED.items()}}
DELIVERED: Final = {"work": {"id": "a", "delivery": "a1", "attempt": 1, "enqueued": "2026-12-24T08:00:01Z", "headers": {}, "payload": None}}


RECEIVER: Final[QueueReceiver[Any]] = QueueReceiver(store="postgres", tls=False, **CONTRACT["opening"]["source"])
MESSAGES: Final[Sequence[Mapping[str, Any]]] = json.loads((SDKS / "messages.json").read_text(encoding="utf-8"))


def span(text: str) -> timedelta:
    """Read a duration as the protocol writes it."""
    return timedelta(microseconds=int(text.removesuffix("us")))


def scripted(folder: Path, **exchange: object) -> Engine:
    """Return an engine that plays an exchange and notes its process and the answers to each of its turns."""
    (folder / "internal").write_bytes((SDKS / "engine.js").read_bytes())
    (folder / "work.json").write_text(json.dumps(exchange), encoding="utf-8")
    return Engine(directory=folder, executable="node")


def answers(folder: Path) -> list[list[Any]]:
    """Return what the engine noted, the opening line first."""
    return [json.loads(line) for line in (folder / "answers").read_text(encoding="utf-8").splitlines()]


def answered(value: object, *requests: int) -> list[object]:
    """Answer each request with the same value."""
    return [{"answer": {"delivery": DELIVERED["work"]["delivery"], "request": request, "value": value}} for request in requests]


def opened(*requests: int) -> list[object]:
    """Open each requested step under a key of its own."""
    return [line for request in requests for line in answered({"opened": {"key": str(request), "unknown": False}}, request)]


def called(request: int, action: object) -> object:
    """State the action a worker sends for a request."""
    return {"call": {"delivery": DELIVERED["work"]["delivery"], "request": request, "action": action}}


def ended(request: int, **failure: object) -> object:
    """State the end of a request, with the failure that ended it."""
    return {"end": {"delivery": DELIVERED["work"]["delivery"], "request": request, **failure}}


def completed(outcome: object) -> object:
    """State the outcome a worker sends for the delivery."""
    return {"complete": {"delivery": DELIVERED["work"]["delivery"], "outcome": outcome}}


def process(folder: Path) -> int:
    """Return the process the engine ran in."""
    return int((folder / "pid").read_text(encoding="utf-8"))


def await_exit(folder: Path) -> None:
    """Block the loop until the engine has exited, and leave it unreaped."""
    with suppress(ChildProcessError):
        os.waitid(os.P_PID, process(folder), os.WEXITED | os.WNOWAIT)


async def working(engine: Engine, handler: Handler, shutdown: asyncio.Event | None = None) -> None:
    """Run a worker as the opening line of the contract states it."""
    opening = CONTRACT["opening"]
    settings = opening["worker"]
    retry = settings["retry"]
    await work(
        RECEIVER,
        handler,
        engine=engine,
        shutdown=shutdown,
        slots=opening["slots"],
        handler_timeout=span(settings["timeout"]),
        retry={**retry, "initial": span(retry["initial"]), "cap": span(retry["cap"])},
        version=settings["version"],
    )


def refusal(schema: Mapping[str, Any] | None, payload: object) -> str | None:
    """Return why a send refuses a payload before its connection gets a statement."""
    sender = QueueSender[Any](store="postgres", url=Secret("a"), pool_url=Secret("b"), name="uploads", tls=False, message=schema)
    try:
        send(cast("AsyncConnection[Any]", MagicMock(spec=AsyncConnection, adapters=adapters)), sender, payload).close()
    except ValueError as error:
        return str(error)
    return None


def charge() -> Never:
    """Fail a payment without a supplier reply."""
    raise ConnectionRefusedError(CONTRACT["failure"])


def charge_amount(value: JsonValue) -> int:
    """Read the current supplier response."""
    match value:
        case {"amount": int(total)}:
            return total
        case _:
            raise ValueError(value)


@pytest.fixture
def connection() -> MagicMock:
    """Provide the app's transaction and return the database's accepted completion."""
    database = MagicMock(spec=AsyncConnection)
    database.transaction.return_value.__aenter__.return_value.savepoint_name = ""
    cursor = database.cursor.return_value.__aenter__.return_value
    cursor.execute = AsyncMock(return_value=cursor)
    cursor.__anext__.return_value = True
    return database


# --- [TESTS] ----------------------------------------------------------------------------

# --- [MESSAGES]


@pytest.mark.parametrize("table", [pytest.param(table, id=table["name"]) for table in MESSAGES])
def test_a_send_holds_a_payload_to_the_schema_every_language_reads(table: Mapping[str, Any]) -> None:
    """Name the path and reason of each refused payload, and admit the others."""
    assert [refusal(table["schema"], refused["payload"]) for refused in table["refused"]] == [f"Cannot send to uploads: payload{refused['path']}: {refused['reason']}" for refused in table["refused"]]
    assert [refusal(table["schema"], payload) for payload in table["admitted"]] == [None] * len(table["admitted"])


def test_a_send_compares_what_its_connection_writes() -> None:
    """Write a tuple with an absent number, which JSON holds as a list with `null`."""
    schema = {"type": "array", "items": {"type": "integer"}}

    assert refusal(schema, (1, 2)) is None
    assert refusal(schema, (1, None)) == "Cannot send to uploads: payload/1: expected integer, found null"


@pytest.mark.parametrize("schema", [pytest.param(None, id="undeclared"), pytest.param({"type": "array", "items": {"type": "number"}}, id="declared")])
@pytest.mark.parametrize(("number", "name"), [(math.nan, "NaN"), (math.inf, "Infinity"), (-math.inf, "-Infinity")])
def test_a_number_that_json_cannot_hold_never_reaches_the_transaction(schema: Mapping[str, Any] | None, number: float, name: str) -> None:
    """Refuse what Python writes as a word, in a message and in a signal."""
    database = cast("AsyncConnection[Any]", MagicMock(spec=AsyncConnection, adapters=adapters))

    assert refusal(schema, [0.5, number]) == f"Cannot send to uploads: JSON holds no {name}"
    assert refusal(None, name) is None
    with pytest.raises(ValueError, match=f"JSON holds no {name}"):
        jobs.signal(database, RECEIVER, "approved", {"score": number}).close()


def test_a_worker_states_the_schema_of_its_queue(tmp_path: Path) -> None:
    """Leave the check of each delivery to the engine."""
    schema = {"type": "string"}

    asyncio.run(work(replace(RECEIVER, message=schema), AsyncMock(), engine=scripted(tmp_path, turns=[{"engine": ["shutdown"], "worker": []}])))

    assert answers(tmp_path)[0][0]["worker"] == {"message": schema}


# --- [PROTOCOL]


def test_a_schedule_sequence_reaches_the_worker_in_order(tmp_path: Path) -> None:
    """Send a sequence that the JSON encoder cannot serialize directly."""
    schedules = UserList[Schedule]([{"cron": "0 4 * * *", "name": "digest"}, {"cron": "0 9 * * *", "missed": "skip"}])
    engine = scripted(tmp_path, turns=[{"engine": ["shutdown"], "worker": []}])

    asyncio.run(work(RECEIVER, AsyncMock(), schedules=schedules, engine=engine))

    assert answers(tmp_path)[0][0]["worker"]["schedules"] == schedules


def test_an_unencodable_opening_leaves_no_engine_waiting_for_input() -> None:
    """Fail to encode a worker version before starting the child."""
    engine = MagicMock(spec=Engine)

    with pytest.raises(UnicodeEncodeError):
        asyncio.run(work(RECEIVER, AsyncMock(), version="\ud800", engine=engine))

    engine.start_async.assert_not_awaited()


def test_an_engine_that_ends_before_it_reads_fails_the_worker_with_its_status(tmp_path: Path) -> None:
    """Lose the opening line to an engine that has already gone."""
    with pytest.raises(RuntimeError, match="exited with status 1"):
        asyncio.run(work(RECEIVER, AsyncMock(), engine=Engine(directory=tmp_path, executable="false")))


@pytest.mark.parametrize("factory", [pytest.param(None, id="scheduled"), pytest.param(asyncio.eager_task_factory, id="eager")])
@pytest.mark.parametrize("row", [pytest.param(row, id=row["name"]) for row in (*CONTRACT["served"], *CONTRACT["faulted"], *CONTRACT["asked"])])
def test_the_worker_keeps_the_contract(tmp_path: Path, caplog: pytest.LogCaptureFixture, row: Mapping[str, Any], factory: Callable[..., asyncio.Task[None]] | None) -> None:
    """Follow the words of each payload, one list for each attempt."""
    shutdown = asyncio.Event()
    raised: list[Exception] = []
    observed: dict[str, list[object]] = {"reasons": [], "effects": [], "results": []}

    def fail() -> Never:
        raise ConnectionRefusedError(CONTRACT["failure"])

    async def follow(word: Any, job: Job) -> Retry | Failed | None:
        match word:
            case "stop":
                shutdown.set()
            case "fail":
                fail()
            case "hold" | "absorb":
                try:
                    await asyncio.Event().wait()
                except asyncio.CancelledError as cancelled:
                    observed["reasons"].append(str(cancelled))
                    if word == "hold":
                        raise
            case {"step": str(name), **effect}:

                async def run() -> object:
                    observed["effects"].append(name)
                    for asked in effect.get("asks", ()):
                        await follow(asked, job)
                    return fail() if "fails" in effect else effect["returns"]

                observed["results"].append(await job.step(name, run))
            case {"effect": str(name), **replies}:

                async def reply(call: str, *reserved: str | None) -> Any:
                    observed["effects"].append(" ".join(filter(None, (call, *reserved))))
                    for asked in replies.get("asks", ()):
                        await follow(asked, job)
                    match replies[call]:
                        case {"result": result, **receipt}:
                            return EffectApplied(result, **receipt)
                        case {"unknown": True, **receipt}:
                            return EffectUnknown(**receipt)
                        case word:
                            return word

                observed["results"].append(await job.step_external(name, partial(reply, "lookup"), partial(reply, "dispatch")))
            case {"sleep": str(duration)}:
                try:
                    await job.sleep(span(duration))
                except asyncio.CancelledError as suspended:
                    observed["reasons"].append(str(suspended))
                    raise
            case {"wait": str(name), "timeout": str(timeout)}:
                try:
                    observed["results"].append({"signal": await job.wait(name, timeout=span(timeout))})
                except TimeoutError:
                    observed["results"].append("timeout")
            case {"answers": "postponed"}:
                return Retry(span(CONTRACT["outcomes"]["postponed"]["retry"]["delay"]))
            case {"answers": str(answer)}:
                return Failed(**CONTRACT["outcomes"][answer]["failed"])
            case _:
                pytest.fail(f"The contract holds an unknown word {word}")
        return None

    async def handler(job: Job) -> Retry | Failed | None:
        payload: Any = job.payload
        try:
            for word in payload[job.attempt - 1]:
                if outcome := await follow(word, job):
                    return outcome
        except Exception as failure:
            raised.append(failure)
            raise
        return None

    def stated(answer: Any) -> object:
        match answer:
            case {"outcome": outcome, **lease}:
                return {"complete": {**lease, "outcome": OUTCOMES[outcome]}}
            case {"end": {"failure": {"reason": reason}, **call}}:
                return {"end": {**call, "failure": {"reason": RAISED.get(reason, reason)}}}
            case _:
                return answer

    def told(turn: list[Any]) -> list[object]:
        return sorted(map(stated, turn), key=lambda answer: answer != "shutdown")

    with asyncio.Runner() as runner, pytest.raises(RuntimeError) if "fails" in row else nullcontext():
        runner.get_loop().set_task_factory(factory)
        runner.run(working(scripted(tmp_path, **row), handler, shutdown))

    assert observed == {name: row.get(name, []) for name in observed}
    assert [record.exc_info[1] for record in caplog.records if record.name == work.__module__ and isinstance(record.exc_info, tuple)] == raised
    assert list(map(told, answers(tmp_path))) == [told(turn) for turn in ([{"protocol": PROTOCOL, **CONTRACT["opening"]}], *(turn["worker"] for turn in row["turns"])) if turn]
    with pytest.raises(ChildProcessError):
        os.waitpid(process(tmp_path), os.WNOHANG)


# --- [TRANSACTIONS]


@pytest.mark.parametrize("name", ["step", "completion"])
def test_a_lost_commit_reply_recovers_the_transaction_without_repeating_writes(name: str, connection: MagicMock) -> None:
    """Lose the connection after submitting commit and recover via the engine."""
    exchange = CONTRACT["transactions"][name]
    opening, reservation, *_, recovery, shutdown = exchange["turns"]
    delivery = opening["engine"][0]["work"]
    lease = delivery["id"], delivery["delivery"]
    identity = reservation["engine"][0]["answer"]["value"]["opened"]["key"] if name == "step" else None
    result = recovery["engine"][0]["answer"]["value"]["recorded"]
    pending: dict[tuple[str, str], dict[str | None, object]] = {}
    ledger: dict[tuple[str, str], dict[str | None, object]] = {}
    write = AsyncMock(return_value=(result,))
    incoming: asyncio.Queue[bytes] = asyncio.Queue()
    engine = MagicMock(spec=Engine)
    worker = MagicMock()
    engine.start_async.return_value = worker
    worker.returncode = 0
    worker.communicate = AsyncMock()
    worker.stdin = MagicMock(spec=asyncio.StreamWriter)
    worker.stdin.is_closing.return_value = False
    worker.stdout.readline = incoming.get
    turns = iter(exchange["turns"])

    def respond(line: bytes) -> None:
        if "end" in json.loads(line):
            return
        turn = next(turns)
        (message,) = turn["engine"]
        worker.stdin.is_closing.return_value = turn is shutdown
        if turn is recovery and identity is not None:
            message = {"answer": {**message["answer"], "value": {"recorded": ledger[lease][identity]}}}
        incoming.put_nowait(json.dumps(message).encode() + b"\n")

    def execute(statement: str, parameters: tuple[Any, ...]) -> object:
        match statement.partition("(")[0], parameters:
            case "SELECT jobs.open_operation", (job, delivery):
                pending[job, delivery] = {}
            case "SELECT jobs.finish_step", (job, delivery, step, Jsonb(obj=value)):
                pending[job, delivery][step] = value
            case "SELECT jobs.complete", (job, delivery):
                pending[job, delivery][None] = True
            case _:
                pytest.fail(f"Unexpected operation {statement} with {parameters}")
        return DEFAULT

    def commit(_kind: object, error: BaseException | None, _trace: object) -> None:
        if error is None:
            ledger[lease] = pending.pop(lease)
            raise ConnectionError

    connection.cursor.return_value.__aenter__.return_value.execute.side_effect = execute
    connection.transaction.return_value.__aexit__.side_effect = commit
    worker.stdin.write.side_effect = respond
    recovered: list[JsonValue] = []

    async def handler(job: Job) -> None:
        if identity is None:
            await job.complete_in_transaction(connection, write)
        else:
            recovered.append(await job.step_in_transaction("reserve", connection, write))

    asyncio.run(working(engine, handler, asyncio.Event()))

    write.assert_awaited_once_with(connection)
    assert recovered == ([] if identity is None else [[result]])
    assert [json.loads(sent.args[0]) for sent in worker.stdin.write.call_args_list[1:]] == [reply for turn in exchange["turns"] for reply in turn["worker"]]


@pytest.mark.parametrize(
    "error",
    [
        pytest.param(CommitUnknownError("a", "a1"), id="commit"),
        pytest.param(EffectUnknownError("charge-1", "receipt-1"), id="effect"),
        pytest.param(OperationError("apply", os.EX_TEMPFAIL, "no reply", {"id": "0198c0de-6f1a-7c3e-9b2d-5a4f3e2d1c0b"}), id="operation"),
    ],
)
def test_a_failure_from_another_process_still_identifies_what_to_recover(error: Exception) -> None:
    """Carry each uncertain outcome over a process boundary, as a process pool does."""
    received = ForkingPickler.loads(ForkingPickler.dumps(error))

    assert (type(received), vars(received), str(received)) == (type(error), vars(error), str(error))


def test_a_lost_delivery_during_commit_recovery_keeps_both_causes(tmp_path: Path, connection: MagicMock) -> None:
    """Lose the lease after sending the readback for an interrupted commit."""
    opening, check, _, shutdown = CONTRACT["transactions"]["completion"]["turns"]
    delivery = opening["engine"][0]["work"]
    turns = [opening, check, {"engine": [{"revoke": {"delivery": delivery["delivery"], "reason": "lost"}}], "worker": []}, shutdown]
    interrupted = ConnectionError()
    connection.transaction.return_value.__aexit__.side_effect = interrupted
    unknown: list[CommitUnknownError] = []

    async def handler(job: Job) -> None:
        try:
            await job.complete_in_transaction(connection, AsyncMock())
        except CommitUnknownError as error:
            unknown.append(error)

    asyncio.run(working(scripted(tmp_path, turns=turns), handler, asyncio.Event()))

    (failure,) = unknown
    assert (failure.job, failure.delivery) == (delivery["id"], delivery["delivery"])
    assert isinstance(failure.__cause__, BaseExceptionGroup)
    lost, cancelled = failure.__cause__.exceptions
    assert lost is interrupted
    assert isinstance(cancelled, asyncio.CancelledError)


@pytest.mark.parametrize(
    ("savepoint", "status"),
    [
        pytest.param("outer", AsyncTransaction.Status.COMMITTED, id="savepoint"),
        pytest.param(None, AsyncTransaction.Status.FAILED, id="connection-closed-before-commit"),
        pytest.param(None, AsyncTransaction.Status.ROLLED_BACK_EXPLICITLY, id="rollback"),
    ],
)
def test_a_delivery_cannot_complete_without_a_commit(tmp_path: Path, savepoint: str | None, status: AsyncTransaction.Status, connection: MagicMock) -> None:
    """Reject a nested transaction and a transaction that exits without sending COMMIT."""
    turns = [{"engine": [DELIVERED], "worker": [None]}, {"engine": opened(1), "worker": [None, None]}, {"engine": ["shutdown"], "worker": []}]
    scope = connection.transaction.return_value
    transaction = scope.__aenter__.return_value
    transaction.savepoint_name = savepoint
    transaction.status = status
    write = AsyncMock()
    if status is AsyncTransaction.Status.ROLLED_BACK_EXPLICITLY:
        write.side_effect = Rollback
        scope.__aexit__.return_value = True

    async def handler(job: Job) -> None:
        with suppress(RuntimeError):
            await job.complete_in_transaction(connection, write)

    asyncio.run(working(scripted(tmp_path, turns=turns), handler, asyncio.Event()))

    assert write.await_args_list == ([call(connection)] if savepoint is None else [])
    failure, settled = answers(tmp_path)[-1]
    assert "failure" in failure["end"]
    assert settled == completed("completed")


class UnreadStepsError(DatabaseError):
    """Refusal of a run that no longer reads what it recorded."""

    sqlstate = "JB004"


def test_a_changed_workflow_is_told_by_its_state_under_the_error_of_an_orm(tmp_path: Path, connection: MagicMock) -> None:
    """Refuse the completion with an error that the app's driver wraps in its own."""
    turns = [{"engine": [DELIVERED], "worker": [None]}, {"engine": opened(1), "worker": [None, None]}, {"engine": ["shutdown"], "worker": []}]

    def execute(statement: str, _: tuple[str, ...]) -> object:
        if statement.startswith("SELECT jobs.complete"):
            raise RuntimeError("flush failed") from UnreadStepsError("unread steps")
        return DEFAULT

    connection.cursor.return_value.__aenter__.return_value.execute.side_effect = execute

    async def handler(job: Job) -> None:
        with suppress(RuntimeError):
            await job.complete_in_transaction(connection, AsyncMock())

    asyncio.run(working(scripted(tmp_path, turns=turns), handler, asyncio.Event()))

    assert answers(tmp_path)[-1] == [ended(1, failure={"reason": "RuntimeError: flush failed", "code": "JB004"}), completed("completed")]


@pytest.mark.parametrize(
    ("refusal", "lookups"),
    [pytest.param(UniqueViolation("commit failed"), [], id="refused"), pytest.param(AdminShutdown("commit failed"), [called(1, "read")], id="server-stopped")],
)
def test_a_commit_is_looked_up_unless_postgresql_refused_it(tmp_path: Path, connection: MagicMock, refusal: DatabaseError, lookups: list[object]) -> None:
    """Fail a commit with the state of a constraint or of a server that stops."""
    looked_up = [{"engine": opened(1), "worker": lookups}] if lookups else []
    turns = [{"engine": [DELIVERED], "worker": [None]}, *looked_up, {"engine": opened(1), "worker": [None, None]}, {"engine": ["shutdown"], "worker": []}]
    connection.transaction.return_value.__aexit__.side_effect = refusal
    raised: list[DatabaseError] = []

    async def handler(job: Job) -> None:
        try:
            await job.complete_in_transaction(connection, AsyncMock())
        except DatabaseError as failure:
            raised.append(failure)

    asyncio.run(working(scripted(tmp_path, turns=turns), handler, asyncio.Event()))

    assert raised == [refusal]
    assert answers(tmp_path)[2:-1] == [[lookup] for lookup in lookups]
    assert answers(tmp_path)[-1][-1] == completed("completed")


# --- [EXTERNAL_EFFECTS]


def test_an_applied_charge_keeps_its_receipt_when_the_delivery_expires(tmp_path: Path) -> None:
    """Lose the delivery between the supplier accepting the charge and the handler recording it."""
    reservation = {"key": "payment", "unknown": False}
    turns = [
        {"engine": [DELIVERED], "worker": [None]},
        {"engine": answered({"opened": reservation}, 1), "worker": [None]},
        {"engine": answered({"opened": reservation}, 1), "worker": ["shutdown"]},
        {"engine": [{"revoke": {"delivery": "a1", "reason": "lost"}}], "worker": []},
        {"engine": ["shutdown"], "worker": []},
    ]
    shutdown = asyncio.Event()
    applied = EffectApplied({"amount": 7}, "ch_1")
    failures: list[EffectUnknownError] = []

    async def charge(_: str) -> EffectApplied[dict[str, int]]:
        shutdown.set()
        with suppress(asyncio.CancelledError):
            await asyncio.Event().wait()
        return applied

    async def handler(job: Job) -> None:
        try:
            await job.step_external("charge", AsyncMock(), charge)
        except EffectUnknownError as failure:
            failures.append(failure)

    asyncio.run(working(scripted(tmp_path, turns=turns), handler, shutdown))

    (failure,) = failures
    assert (failure.key, failure.receipt) == (reservation["key"], applied.receipt)
    assert isinstance(failure.__cause__, asyncio.CancelledError)


@pytest.mark.parametrize("outcome", [pytest.param(EffectUnknown("ch_1"), id="unknown"), pytest.param(EffectApplied(object(), "ch_1"), id="unencodable")])
def test_an_uncertain_nested_charge_saves_its_receipt_before_failing(tmp_path: Path, outcome: EffectOutcome[object]) -> None:
    """Keep the parent and request identity when sending a receipt without a result."""
    turns = [
        {"engine": [DELIVERED], "worker": [None]},
        {"engine": opened(1), "worker": [None]},
        {"engine": answered({"opened": {"key": "payment", "unknown": False}}, 2), "worker": [None]},
        {"engine": answered({"opened": {"key": "payment", "unknown": False}}, 2), "worker": [None]},
        {"engine": answered({"opened": {"key": "payment", "unknown": True, "receipt": "ch_1"}}, 2), "worker": [None, None, None]},
        {"engine": ["shutdown"], "worker": []},
    ]
    lookup = AsyncMock()
    charge = AsyncMock(return_value=outcome)

    async def handler(job: Job) -> Retry:
        with pytest.raises(EffectUnknownError) as error:
            await job.step("order", lambda: job.step_external("charge", lookup, charge))
        assert (error.value.key, error.value.receipt) == ("payment", "ch_1")
        return Retry()

    asyncio.run(working(scripted(tmp_path, turns=turns), handler, asyncio.Event()))

    lookup.assert_not_awaited()
    charge.assert_awaited_once_with("payment")
    replies = answers(tmp_path)
    assert replies[2:5] == [[called(2, {"open": {"within": 1, "operation": {"effect": {"name": "charge"}}}})], [called(2, "prepare")], [called(2, {"record": {"receipt": "ch_1"}})]]
    assert replies[-1][-1] == completed(OUTCOMES["cancelled"])


# --- [CANCELLATION]


@pytest.mark.parametrize(
    ("requests", "reply", "status"),
    [
        pytest.param(2, [], None, id="same-turn"),
        pytest.param(1, [{"revoke": {"delivery": "a1", "reason": "shutdown"}}], None, id="during-drain"),
        pytest.param(1, ["shutdown"], None, id="after-acknowledgement"),
        pytest.param(1, [{"cancel": {"delivery": "a1", "reason": "timeout"}}, "shutdown"], 75, id="after-exit"),
    ],
)
def test_a_second_cancellation_stops_the_engine_waits_for_cleanup_and_keeps_an_earlier_failure(tmp_path: Path, requests: int, reply: list[object], status: int | None) -> None:
    """Cancel on entry and again from cleanup, which starts once the engine answers the first request."""
    engine = scripted(tmp_path, turns=[{"engine": [DELIVERED], "worker": ["shutdown"]}, {"engine": reply, "worker": []}], status=status)
    cleaned: list[str] = []
    previous = signal.getsignal(signal.SIGTERM)

    async def handler(job: Job) -> None:
        for _ in range(requests):
            worker.cancel()
        try:
            await asyncio.Event().wait()
        finally:
            if status is not None:
                await_exit(tmp_path)
            worker.cancel()
            released = asyncio.Event()
            asyncio.get_running_loop().call_soon(released.set)
            await released.wait()
            cleaned.append(job.delivery)

    with asyncio.Runner() as runner:
        worker = runner.get_loop().create_task(working(engine, handler))
        with pytest.raises(asyncio.CancelledError) as cancelled:
            runner.get_loop().run_until_complete(worker)
    assert cleaned == ["a1"]
    assert signal.getsignal(signal.SIGTERM) is previous
    assert isinstance(cancelled.value.__cause__, RuntimeError) if status is not None else cancelled.value.__cause__ is None
    with pytest.raises(ChildProcessError):
        os.waitpid(process(tmp_path), os.WNOHANG)


def test_the_first_sigterm_drains_and_leaves_the_second_to_the_program(tmp_path: Path) -> None:
    """Keep a late worker from reopening delivery while the first handler drains."""
    turns = [{"engine": [DELIVERED], "worker": ["shutdown"]}, {"engine": [{"revoke": {"delivery": "a1", "reason": "shutdown"}}, "shutdown"], "worker": []}]
    left: list[object] = []
    late = MagicMock(spec=Engine)
    late.start_async.side_effect = FileNotFoundError

    async def handler(_: Job) -> None:
        signal.raise_signal(signal.SIGTERM)
        try:
            await working(late, AsyncMock())
            await asyncio.Event().wait()
        finally:
            left.append(signal.getsignal(signal.SIGTERM))

    asyncio.run(working(scripted(tmp_path, turns=turns), handler))

    late.start_async.assert_not_awaited()
    assert left == [signal.SIG_DFL]
    assert answers(tmp_path)[1:] == [["shutdown"]]
    with pytest.raises(FileNotFoundError):
        asyncio.run(working(late, AsyncMock()))


# --- [WORKFLOWS]


@pytest.mark.parametrize(("outcome", "sent"), [pytest.param(None, "completed", id="completes"), pytest.param(Failed(), OUTCOMES["rejected"], id="fails")])
def test_a_handler_that_passes_over_a_failed_step_leaves_the_verdict_to_the_engine(tmp_path: Path, outcome: Failed | None, sent: object) -> None:
    """Return from a handler as if the step had passed."""
    turns = [{"engine": [DELIVERED], "worker": [None]}, {"engine": opened(1), "worker": [None, None]}, {"engine": ["shutdown"], "worker": []}]

    async def handler(job: Job) -> Failed | None:
        with suppress(ConnectionRefusedError):
            await job.step("charge", charge)
        return outcome

    asyncio.run(working(scripted(tmp_path, turns=turns), handler, asyncio.Event()))

    assert answers(tmp_path)[-1] == [ended(1, failure={"reason": RAISED["failed"]}), completed(sent)]


def test_a_call_the_handler_gives_up_is_a_failed_one(tmp_path: Path) -> None:
    """Cancel a single outstanding request and let the handler return."""
    turns = [{"engine": [DELIVERED], "worker": [None, None, None]}, {"engine": ["shutdown"], "worker": []}]

    async def handler(job: Job) -> None:
        step = asyncio.create_task(job.step("charge", charge), eager_start=True)
        step.cancel()
        with suppress(asyncio.CancelledError):
            await step

    asyncio.run(working(scripted(tmp_path, turns=turns), handler, asyncio.Event()))

    assert answers(tmp_path)[-1][1:] == [ended(1, failure={}), completed("completed")]


def test_a_rejected_replay_fails_the_step_without_repeating_its_effect(tmp_path: Path) -> None:
    """Reject a result from an earlier schema before acknowledging it."""
    stored = [7]
    turns = [{"engine": [DELIVERED], "worker": [None]}, {"engine": answered({"recorded": stored}, 1), "worker": [None, None]}, {"engine": ["shutdown"], "worker": []}]
    charge = AsyncMock()
    rejected: list[object] = []

    async def handler(job: Job) -> None:
        try:
            await job.step("charge", charge, decode=charge_amount)
        except ValueError as failure:
            rejected.extend(failure.args)
            raise

    asyncio.run(working(scripted(tmp_path, turns=turns), handler, asyncio.Event()))

    charge.assert_not_awaited()
    _, (failed, settled) = answers(tmp_path)[1:]
    assert rejected == [stored]
    assert failed == ended(1, failure={"reason": settled["complete"]["outcome"]["retry"]["reason"]})


def test_each_call_is_asked_for_as_the_handler_makes_it_and_the_end_waits_for_all(tmp_path: Path) -> None:
    """Gather an outer step with two inner ones, a step beside it, and a sleep."""

    def opening(request: int, name: str, **within: int) -> object:
        return called(request, {"open": {**within, "operation": {"step": {"name": name}}}})

    def recording(request: int, result: object) -> object:
        return called(request, {"record": {"result": result}})

    turns: list[tuple[list[object], list[object]]] = [
        ([DELIVERED], [opening(1, "order"), opening(2, "audit"), called(3, {"open": {"operation": {"sleep": {"duration": "1000000us"}}}})]),
        (opened(1), [opening(4, "mail", within=1), opening(5, "charge", within=1)]),
        (opened(5), [recording(5, "charge")]),
        (opened(4, 2), [recording(4, "mail"), recording(2, "audit")]),
        (answered({"recorded": 7}, 5, 4, 2), [ended(5), ended(4), ended(2), recording(1, [7, 7])]),
        (answered({"recorded": True}, 1, 3), [ended(1), ended(3), completed("completed")]),
        (["shutdown"], []),
    ]

    async def handler(job: Job) -> None:
        async def order() -> list[JsonValue]:
            return await asyncio.gather(*(job.step(name, AsyncMock(return_value=name)) for name in ("mail", "charge")))

        await asyncio.gather(job.step("order", order), job.step("audit", AsyncMock(return_value="audit")), job.sleep(timedelta(seconds=1)))

    engine = scripted(tmp_path, turns=[{"engine": lines, "worker": requests} for lines, requests in turns])
    asyncio.run(working(engine, handler, asyncio.Event()))

    assert answers(tmp_path)[1:] == [requests for _, requests in turns if requests]


def test_a_failure_leaves_the_step_beside_it_time_to_be_recorded(tmp_path: Path) -> None:
    """Fail one of two steps while the other still runs."""
    turns = [
        {"engine": [DELIVERED], "worker": [None, None]},
        {"engine": opened(1, 2), "worker": [None, None]},
        {"engine": answered({"recorded": None}, 2), "worker": [None, None]},
        {"engine": ["shutdown"], "worker": []},
    ]

    async def handler(job: Job) -> None:
        failed = asyncio.Event()

        async def mail() -> None:
            await failed.wait()

        try:
            await asyncio.gather(job.step("charge", charge), job.step("mail", mail))
        finally:
            failed.set()

    asyncio.run(working(scripted(tmp_path, turns=turns), handler, asyncio.Event()))

    assert answers(tmp_path)[2:] == [
        [ended(1, failure={"reason": RAISED["failed"]}), called(2, {"record": {"result": None}})],
        [ended(2), completed(OUTCOMES["failed"])],
    ]


@pytest.mark.parametrize(("position", "sent"), [(12, {"at": 12}), ("end", "end")])
def test_a_consumer_reads_a_stream_with_the_group_of_its_app(tmp_path: Path, position: int | Literal["end"], sent: object) -> None:
    """Hand a record to its handler with its position in the requested consumer group."""
    record = {"work": {**DELIVERED["work"], "position": 12, "payload": {"card": "4242"}}}
    engine = scripted(tmp_path, turns=[{"engine": [record], "worker": [None]}, {"engine": ["shutdown"], "worker": []}])
    handler = AsyncMock(return_value=None)

    stream = Stream(store="postgres", tls=False, app="media", **CONTRACT["opening"]["source"])
    asyncio.run(subscribe(stream, "thumbnails", handler, position=position, engine=engine, shutdown=asyncio.Event()))

    (delivery,) = handler.await_args_list
    (job,) = delivery.args
    assert (job.position, job.payload) == (record["work"]["position"], record["work"]["payload"])
    assert answers(tmp_path)[0][0]["source"]["group"] == {"name": "media/thumbnails", "from": sent}
