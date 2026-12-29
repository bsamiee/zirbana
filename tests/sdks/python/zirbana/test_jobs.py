"""Hold the worker to the exchanges every language shares, and to the cancellation and signals of its own program."""

import asyncio
from collections import UserList
from collections.abc import Callable, Mapping
from contextlib import nullcontext, suppress
from dataclasses import dataclass
from datetime import timedelta
import json
import os
from pathlib import Path
import signal
from typing import Any, ClassVar, Final, Literal, Never, TYPE_CHECKING
from unittest.mock import AsyncMock, call, DEFAULT, MagicMock
from psycopg import AsyncConnection, AsyncTransaction, Rollback
from psycopg.types.json import Jsonb
import pytest
from zirbana.engine import Engine
from zirbana.jobs import CommitUnknownError, EffectApplied, EffectOutcome, EffectUnknown, EffectUnknownError, Failed, Handler, Job, PROTOCOL, Retry, Schedule, subscribe, work
from zirbana.operations import JsonValue

# --- [FIXTURES] -------------------------------------------------------------------------

SDKS: Final = Path(__file__).parents[2]
CONTRACT: Final[Mapping[str, Any]] = json.loads((SDKS / "jobs.json").read_text(encoding="utf-8"))
RAISED: Final = {"failed": f"ConnectionRefusedError: {CONTRACT['failure']}", "refused": f"RuntimeError: {CONTRACT['failure']}"}
OUTCOMES: Final = {**CONTRACT["outcomes"], **{name: {"retry": {"delay": None, "reason": reason}} for name, reason in RAISED.items()}}
DELIVERED: Final = {"work": {"id": "a", "delivery": "a1", "attempt": 1, "enqueued": "2026-12-24T08:00:01Z", "headers": {}, "payload": None}}


@dataclass(frozen=True, slots=True, kw_only=True)
class Source:
    """An untyped PostgreSQL connection."""

    name: str
    url: str
    pool_url: str

    if TYPE_CHECKING:

        def _message(self, message: object, /) -> object: ...


class Receiver(Source):
    """A PostgreSQL queue with receiver access."""

    role: ClassVar[Literal["receiver"]] = "receiver"


@dataclass(frozen=True, slots=True, kw_only=True)
class Stream(Source):
    """A stream of the app that reads it."""

    app: str = "media"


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


def recorded(*requests: int, **result: object) -> list[object]:
    """Open each requested step or return the stored result."""
    return [{"recorded": {"delivery": DELIVERED["work"]["delivery"], "request": request, **(result or {"step": str(request)})}} for request in requests]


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
        Receiver(**opening["source"]),
        handler,
        engine=engine,
        shutdown=shutdown,
        slots=opening["slots"],
        handler_timeout=span(settings["timeout"]),
        retry={**retry, "initial": span(retry["initial"]), "cap": span(retry["cap"])},
        version=settings["version"],
    )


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

# --- [PROTOCOL]


def test_a_schedule_sequence_reaches_the_worker_in_order(tmp_path: Path) -> None:
    """Send a sequence that the JSON encoder cannot serialize directly."""
    schedules = UserList[Schedule]([{"cron": "0 4 * * *", "name": "digest"}, {"cron": "0 9 * * *", "missed": "skip"}])
    engine = scripted(tmp_path, turns=[{"engine": ["shutdown"], "worker": []}])

    asyncio.run(work(Receiver(**CONTRACT["opening"]["source"]), AsyncMock(), schedules=schedules, engine=engine))

    assert answers(tmp_path)[0][0]["worker"]["schedules"] == schedules


def test_an_unencodable_opening_leaves_no_engine_waiting_for_input() -> None:
    """Fail to encode a worker version before starting the child."""
    engine = MagicMock(spec=Engine)

    with pytest.raises(UnicodeEncodeError):
        asyncio.run(work(Receiver(**CONTRACT["opening"]["source"]), AsyncMock(), version="\ud800", engine=engine))

    engine.start_async.assert_not_awaited()


@pytest.mark.parametrize("method", [pytest.param(lambda writer: writer.write, id="write"), pytest.param(lambda writer: writer.drain, id="drain")])
def test_a_broken_opening_pipe_still_reaps_the_engine(method: Callable[[MagicMock], MagicMock]) -> None:
    """Lose the opening line either immediately or while flushing buffered bytes."""
    engine = MagicMock(spec=Engine)
    child = MagicMock(returncode=None, stdin=MagicMock(spec=asyncio.StreamWriter), communicate=AsyncMock())
    engine.start_async.return_value = child
    method(child.stdin).side_effect = BrokenPipeError

    with pytest.raises(BrokenPipeError):
        asyncio.run(work(Receiver(**CONTRACT["opening"]["source"]), AsyncMock(), engine=engine))

    child.kill.assert_called_once()
    child.communicate.assert_awaited_once()


@pytest.mark.parametrize("factory", [pytest.param(None, id="scheduled"), pytest.param(asyncio.eager_task_factory, id="eager")])
@pytest.mark.parametrize("row", [pytest.param(row, id=row["name"]) for row in (*CONTRACT["served"], *CONTRACT["faulted"], *CONTRACT["asked"])])
def test_the_worker_keeps_the_contract(tmp_path: Path, caplog: pytest.LogCaptureFixture, row: Mapping[str, Any], factory: Callable[..., asyncio.Task[None]] | None) -> None:
    """Follow the words of each payload, one list for each attempt."""
    shutdown = asyncio.Event()
    raised: list[Exception] = []
    observed: dict[str, list[object]] = {"reasons": [], "effects": [], "results": []}

    def fail() -> Never:
        raise ConnectionRefusedError(CONTRACT["failure"])

    async def follow(word: object, job: Job) -> Retry | Failed | None:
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
                    for asked in asks if isinstance(asks := effect.get("asks"), list) else ():
                        await follow(asked, job)
                    return fail() if "fails" in effect else effect["returns"]

                observed["results"].append(await job.step(name, run))
            case {"sleep": str(duration)}:
                await job.sleep(span(duration))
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
            case {"failed": {"reason": reason, **call}}:
                return {"failed": {**call, "reason": RAISED.get(reason, reason)}}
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
    identity = reservation["engine"][0]["recorded"].get("step")
    result = recovery["engine"][0]["recorded"]["result"]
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
        if "decoded" in json.loads(line):
            return
        turn = next(turns)
        (message,) = turn["engine"]
        worker.stdin.is_closing.return_value = turn is shutdown
        if turn is recovery:
            message = {"recorded": {**message["recorded"], "result": ledger[lease][identity]}}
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


def test_a_lost_delivery_during_commit_recovery_keeps_both_causes(tmp_path: Path, connection: MagicMock) -> None:
    """Lose the lease after sending the readback for an interrupted commit."""
    opening, check, recovery, shutdown = CONTRACT["transactions"]["completion"]["turns"]
    delivery = opening["engine"][0]["work"]
    cancel = {"cancel": {"delivery": delivery["delivery"], "reason": "lost"}}
    turns = [opening, check, {**recovery, "engine": [cancel]}, shutdown]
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
    turns = [{"engine": [DELIVERED], "worker": [None]}, {"engine": [{"recorded": {"delivery": "a1", "request": 1}}], "worker": [None]}, {"engine": ["shutdown"], "worker": []}]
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
    assert answers(tmp_path)[-1] == [{"complete": {"id": "a", "delivery": "a1", "outcome": OUTCOMES["cancelled"]}}]


# --- [EXTERNAL_EFFECTS]


def test_an_interrupted_charge_is_looked_up_by_its_reserved_key_and_receipt(tmp_path: Path) -> None:
    """Read the supplier outcome without dispatching a second charge."""
    exchange = CONTRACT["external"]["recovered"]
    reservation = exchange["turns"][1]["engine"][0]["recorded"]["effect"]
    lookup = AsyncMock(return_value=EffectApplied({"amount": 7}))
    charge = AsyncMock()
    seen: list[int] = []

    async def handler(job: Job) -> None:
        seen.append(await job.step_external("charge", lookup, charge, decode=charge_amount))

    asyncio.run(working(scripted(tmp_path, **exchange), handler, asyncio.Event()))

    lookup.assert_awaited_once_with(reservation["key"], reservation["receipt"])
    charge.assert_not_awaited()
    assert seen == [result["amount"] for result in exchange["results"]]
    assert answers(tmp_path)[1:] == [turn["worker"] for turn in exchange["turns"] if turn["worker"]]


@pytest.mark.parametrize("shutdown", [pytest.param(asyncio.Event(), id="event"), pytest.param(None, id="sigterm")])
def test_a_drain_during_lookup_prevents_a_second_charge(tmp_path: Path, shutdown: asyncio.Event | None) -> None:
    """Begin draining while the supplier is looking for a previous request."""
    opened, reserved, _, finished = CONTRACT["external"]["recovered"]["turns"]
    turns = [opened, {**reserved, "worker": [None, None, None]}, finished]
    charge = AsyncMock(return_value=EffectUnknown())

    def lookup(_: str, _receipt: str | None) -> Literal["absent"]:
        if shutdown is None:
            signal.raise_signal(signal.SIGTERM)
        else:
            shutdown.set()
        return "absent"

    async def handler(job: Job) -> Retry:
        with pytest.raises(EffectUnknownError) as error:
            await job.step_external("charge", AsyncMock(side_effect=lookup), charge)
        assert isinstance(error.value.__cause__, asyncio.CancelledError)
        return Retry()

    asyncio.run(working(scripted(tmp_path, turns=turns), handler, shutdown))

    charge.assert_not_awaited()
    assert [reply["complete"]["outcome"] for reply in answers(tmp_path)[-1] if "complete" in reply] == [OUTCOMES["cancelled"]]


def test_an_applied_charge_keeps_its_receipt_when_the_delivery_expires(tmp_path: Path) -> None:
    """Lose the delivery between the supplier accepting the charge and the handler recording it."""
    reservation = {"key": "payment", "unknown": False}
    turns = [
        {"engine": [DELIVERED], "worker": [None]},
        {"engine": [{"recorded": {"delivery": "a1", "request": 1, "step": reservation["key"], "effect": reservation}}], "worker": ["shutdown"]},
        {"engine": [{"cancel": {"delivery": "a1", "reason": "lost"}}], "worker": [None]},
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
    assert answers(tmp_path)[-1] == [{"complete": {"id": "a", "delivery": "a1", "outcome": OUTCOMES["cancelled"]}}]


@pytest.mark.parametrize("outcome", [pytest.param(EffectUnknown("ch_1"), id="unknown"), pytest.param(EffectApplied(object(), "ch_1"), id="unencodable")])
def test_an_uncertain_nested_charge_saves_its_receipt_before_failing(tmp_path: Path, outcome: EffectOutcome[object]) -> None:
    """Keep the parent and request identity when sending a receipt without a result."""
    reservation = {"delivery": "a1", "request": 2, "step": "payment"}
    turns = [
        {"engine": [DELIVERED], "worker": [None]},
        {"engine": recorded(1), "worker": [None]},
        {"engine": [{"recorded": {**reservation, "effect": {"key": "payment", "unknown": False}}}], "worker": [None]},
        {"engine": [{"recorded": {**reservation, "effect": {"key": "payment", "unknown": True, "receipt": "ch_1"}}}], "worker": [None, None, None]},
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
    asked = {"delivery": "a1", "request": 2, "within": 1, "operation": {"kind": "step", "name": "charge"}, "external": True}
    replies = answers(tmp_path)
    assert replies[2:4] == [[{"ask": asked}], [{"ask": {**asked, "receipt": "ch_1"}}]]
    assert replies[-1][-1] == {"complete": {"id": "a", "delivery": "a1", "outcome": OUTCOMES["cancelled"]}}


# --- [CANCELLATION]


@pytest.mark.parametrize(
    ("requests", "reply", "status"),
    [
        pytest.param(2, [], None, id="same-turn"),
        pytest.param(1, [{"cancel": {"delivery": "a1", "reason": "shutdown"}}], None, id="during-drain"),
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
    turns = [{"engine": [DELIVERED], "worker": ["shutdown"]}, {"engine": [{"cancel": {"delivery": "a1", "reason": "shutdown"}}], "worker": [None]}, {"engine": ["shutdown"], "worker": []}]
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
    assert answers(tmp_path)[1:] == [["shutdown"], [{"complete": {"id": "a", "delivery": "a1", "outcome": OUTCOMES["cancelled"]}}]]
    with pytest.raises(FileNotFoundError):
        asyncio.run(working(late, AsyncMock()))


# --- [WORKFLOWS]


@pytest.mark.parametrize(("outcome", "sent"), [pytest.param(None, "completed", id="completes"), pytest.param(Failed(), OUTCOMES["rejected"], id="fails")])
def test_a_handler_that_passes_over_a_failed_step_leaves_the_verdict_to_the_engine(tmp_path: Path, outcome: Failed | None, sent: object) -> None:
    """Return from a handler as if the step had passed."""
    turns = [{"engine": [DELIVERED], "worker": [None]}, {"engine": recorded(1), "worker": [None, None]}, {"engine": ["shutdown"], "worker": []}]

    async def handler(job: Job) -> Failed | None:
        with suppress(ConnectionRefusedError):
            await job.step("charge", charge)
        return outcome

    asyncio.run(working(scripted(tmp_path, turns=turns), handler, asyncio.Event()))

    assert answers(tmp_path)[-1] == [{"failed": {"delivery": "a1", "request": 1, "reason": RAISED["failed"]}}, {"complete": {"id": "a", "delivery": "a1", "outcome": sent}}]


def test_a_call_the_handler_gives_up_is_a_failed_one(tmp_path: Path) -> None:
    """Cancel a single outstanding request and let the handler return."""
    turns = [{"engine": [DELIVERED], "worker": [None, None, None]}, {"engine": ["shutdown"], "worker": []}]

    async def handler(job: Job) -> None:
        step = asyncio.create_task(job.step("charge", charge), eager_start=True)
        step.cancel()
        with suppress(asyncio.CancelledError):
            await step

    asyncio.run(working(scripted(tmp_path, turns=turns), handler, asyncio.Event()))

    assert answers(tmp_path)[-1][1:] == [{"failed": {"delivery": "a1", "request": 1}}, {"complete": {"id": "a", "delivery": "a1", "outcome": "completed"}}]


@pytest.mark.parametrize(
    ("envelope", "answer"),
    [
        pytest.param("recorded", {"result": None}, id="missing-signal"),
        pytest.param("recorded", {"step": "approval", "result": "timeout"}, id="opening-with-result"),
        pytest.param("refused", {"result": "timeout"}, id="refusal-with-result"),
    ],
)
def test_an_unreadable_wait_result_fails_its_request_instead_of_timing_out(tmp_path: Path, envelope: str, answer: Mapping[str, object]) -> None:
    """Keep a corrupt answer distinct from a signal timeout."""
    request = {"delivery": DELIVERED["work"]["delivery"], "request": 1}
    turns = [
        {"engine": [DELIVERED], "worker": [None]},
        {"engine": [{envelope: {**request, **answer}}], "worker": [None, None]},
        {"engine": ["shutdown"], "worker": []},
    ]

    async def handler(job: Job) -> None:
        with suppress(TimeoutError):
            await job.wait("approval", timeout=timedelta(minutes=1))

    asyncio.run(working(scripted(tmp_path, turns=turns), handler, asyncio.Event()))

    failed, completed = answers(tmp_path)[-1]
    reason = failed["failed"]["reason"]
    assert failed == {"failed": {**request, "reason": reason}}
    assert completed["complete"]["outcome"] == {"retry": {"delay": None, "reason": reason}}


def test_a_rejected_replay_fails_the_step_without_repeating_its_effect(tmp_path: Path) -> None:
    """Reject a result from an earlier schema before acknowledging it."""
    stored = [7]
    turns = [{"engine": [DELIVERED], "worker": [None]}, {"engine": recorded(1, result=stored), "worker": [None, None]}, {"engine": ["shutdown"], "worker": []}]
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
    (asked,), (failed, completed) = answers(tmp_path)[1:]
    request = asked["ask"]
    assert rejected == [stored]
    assert failed == {"failed": {"delivery": request["delivery"], "request": request["request"], "reason": completed["complete"]["outcome"]["retry"]["reason"]}}


def test_each_call_is_asked_for_as_the_handler_makes_it_and_the_end_waits_for_all(tmp_path: Path) -> None:
    """Gather an outer step with two inner ones, a step beside it, and a sleep."""

    def asked(request: int, name: str, **terms: object) -> object:
        return {"ask": {"delivery": "a1", "request": request, "operation": {"kind": "step", "name": name}, **terms}}

    def decoded(*requests: int) -> list[object]:
        return [{"decoded": {"delivery": "a1", "request": request}} for request in requests]

    turns: list[tuple[list[object], list[object]]] = [
        ([DELIVERED], [asked(1, "order"), asked(2, "audit"), {"ask": {"delivery": "a1", "request": 3, "operation": {"kind": "sleep", "name": "sleep"}, "delay": "1000000us"}}]),
        (recorded(1), [asked(4, "mail", within=1), asked(5, "charge", within=1)]),
        (recorded(5), [asked(5, "charge", within=1, result="charge")]),
        (recorded(4, 2), [asked(4, "mail", within=1, result="mail"), asked(2, "audit", result="audit")]),
        (recorded(5, 4, 2, result=7), [*decoded(5, 4, 2), asked(1, "order", result=[7, 7])]),
        (recorded(1, 3, result=True), [*decoded(1, 3), {"complete": {"id": "a", "delivery": "a1", "outcome": "completed"}}]),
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
        {"engine": recorded(1, 2), "worker": [None, None]},
        {"engine": recorded(2, result=None), "worker": [None, None]},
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
        [{"failed": {"delivery": "a1", "request": 1, "reason": RAISED["failed"]}}, {"ask": {"delivery": "a1", "request": 2, "operation": {"kind": "step", "name": "mail"}, "result": None}}],
        [{"decoded": {"delivery": "a1", "request": 2}}, {"complete": {"id": "a", "delivery": "a1", "outcome": OUTCOMES["failed"]}}],
    ]


@pytest.mark.parametrize(("position", "sent"), [(12, {"at": 12}), ("end", "end")])
def test_a_consumer_reads_a_stream_with_the_group_of_its_app(tmp_path: Path, position: int | Literal["end"], sent: object) -> None:
    """Hand a record to its handler with its position in the requested consumer group."""
    record = {"work": {**DELIVERED["work"], "position": 12, "payload": {"card": "4242"}}}
    engine = scripted(tmp_path, turns=[{"engine": [record], "worker": [None]}, {"engine": ["shutdown"], "worker": []}])
    handler = AsyncMock(return_value=None)

    asyncio.run(subscribe(Stream(**CONTRACT["opening"]["source"]), "thumbnails", handler, position=position, engine=engine, shutdown=asyncio.Event()))

    (delivery,) = handler.await_args_list
    (job,) = delivery.args
    assert (job.position, job.payload) == (record["work"]["position"], record["work"]["payload"])
    assert answers(tmp_path)[0][0]["source"]["group"] == {"name": "media/thumbnails", "from": sent}
