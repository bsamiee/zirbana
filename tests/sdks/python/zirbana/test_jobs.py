"""Play the exchanges every language shares with handlers in Python and C#, and interrupt a worker as its own program does."""

import asyncio
from collections.abc import Callable, Mapping, Sequence
from contextlib import nullcontext, suppress
from dataclasses import dataclass
from datetime import timedelta
from functools import partial, reduce
import json
import math
from multiprocessing.reduction import ForkingPickler
import os
from pathlib import Path
import signal
from string.templatelib import Template
from types import TracebackType
from typing import Any, cast, Final, Self
from unittest.mock import AsyncMock, MagicMock
from opentelemetry.trace import format_trace_id, get_current_span
from psycopg import adapters, AsyncConnection, AsyncTransaction, DatabaseError
import pytest
from zirbana import jobs
from zirbana.connections import QueueReceiver, QueueSender, Secret, Stream
from zirbana.engine import Engine, OperationError
from zirbana.jobs import CommitUnknownError, EffectApplied, EffectUnknown, EffectUnknownError, Failed, Job, PROTOCOL, Retry, send, Steps, subscribe, work, WorkerOptions
from zirbana.testing import FixtureError

# --- [VALUES] ---------------------------------------------------------------------------

SDKS: Final = Path(__file__).parents[2]
CONTRACT: Final[Mapping[str, Any]] = json.loads((SDKS / "jobs.json").read_text(encoding="utf-8"))
SCENARIOS: Final[Sequence[Mapping[str, Any]]] = CONTRACT["scenarios"]
MESSAGES: Final[Sequence[Mapping[str, Any]]] = json.loads((SDKS / "messages.json").read_text(encoding="utf-8"))
SOURCE: Final[Mapping[str, Any]] = {"store": "postgres", "tls": False, "message": CONTRACT["opening"]["worker"]["message"], **CONTRACT["opening"]["source"]}
DELIVERED: Final = {"work": {"id": "a", "delivery": "a1", "attempt": 1, "enqueued": "2026-12-24T08:00:01Z", "headers": {}, "payload": None}}
OPENED: Final = {"answer": {"delivery": "a1", "request": 1, "value": {"opened": {"key": "charge", "unknown": False}}}}

# --- [TYPES] ----------------------------------------------------------------------------


@dataclass
class Transaction:
    """Transaction of an app, whose statement or commit fails with the state a row names."""

    word: Mapping[str, Any]
    savepoint_name: str | None = None
    status: AsyncTransaction.Status = AsyncTransaction.Status.COMMITTED

    def failure(self) -> DatabaseError:
        """Return an error with the state of the row, and with none for a broken connection."""
        error = DatabaseError(CONTRACT["failure"])
        error.sqlstate = self.word.get("fails", self.word.get("refuses"))
        return error

    async def __aenter__(self) -> Self:
        """Begin."""
        return self

    async def __aexit__(self, kind: type[BaseException] | None, _error: BaseException | None, _trace: TracebackType | None) -> None:
        """Commit, and lose or refuse the commit where the row says so."""
        if kind is None and "fails" in self.word:
            raise self.failure()

    def answer(self, statement: Template) -> bool:
        """Confirm a statement, or refuse the completion as an object mapper raises it, under an error of its own."""
        if "refuses" in self.word and "jobs.complete" in "".join(statement.strings):
            raise RuntimeError(CONTRACT["failure"]) from self.failure()
        return True


class Play:
    """Handler that follows the words of its payload, and what it saw on the way."""

    def __init__(self, connect: Callable[..., Any]) -> None:
        """Start without observations, with stand-ins for the connections of an app."""
        self.connect = connect
        self.shutdown = asyncio.Event()
        self.observed: dict[str, list[object]] = {name: [] for name in ("reasons", "effects", "results", "caught")}

    async def handle(self, job: Job[Any]) -> Retry | Failed | None:
        """Follow the words of this attempt until one ends it."""
        for word in job.payload[job.attempt - 1]:
            if outcome := await self.follow(word, job):
                return outcome
        return None

    async def follow(self, word: Any, job: Job[Any], steps: Steps[Any] | None = None) -> Retry | Failed | None:
        """Do what one word says, in the handler or in the effect that was given these steps."""
        reasons, effects, results, caught = self.observed.values()

        async def ask(name: str, *reserved: str | None, given: Steps[Any] | None = None) -> None:
            effects.append(" ".join(filter(None, (name, *reserved))))
            for asked in word.get("asks", ()):
                await self.follow(asked, job, given)

        match word:
            case "stop":
                self.shutdown.set()
            case "fail":
                raise ConnectionRefusedError(CONTRACT["failure"])
            case "describe":
                deadline = None if job.deadline is None else job.deadline.isoformat(timespec="milliseconds").replace("+00:00", "Z")
                results.append({"id": job.id, "attempt": job.attempt, "position": job.position, "deadline": deadline, "headers": job.headers})
            case "trace":
                results.append(format_trace_id(get_current_span().get_span_context().trace_id))
            case "hold" | "absorb":
                try:
                    await asyncio.Event().wait()
                except asyncio.CancelledError:
                    await asyncio.sleep(0)
                    reasons.append(job.cancellation)
                    if word == "hold":
                        raise
            case {"together": words}:
                await asyncio.gather(*(self.follow(each, job) for each in words))
            case {"try": words}:
                with suppress(OSError, RuntimeError, asyncio.CancelledError):
                    try:
                        for each in words:
                            await self.follow(each, job)
                    except EffectUnknownError as error:
                        caught.append({"effect": error.key, "receipt": error.receipt})
                    except CommitUnknownError as error:
                        caught.append({"job": error.job, "delivery": error.delivery})
                    except DatabaseError as error:
                        caught.append({"state": error.sqlstate})
            case {"step": str(name)}:

                async def run(given: Steps[Any]) -> object:
                    await ask(name, given=given)
                    return await self.follow("fail", job) if "fails" in word else word["returns"]

                results.append(await (steps or job).step(name, run))
            case {"effect": str(name)}:

                async def supply(call: str, *reserved: str | None) -> Any:
                    await ask(call, *reserved)
                    match word[call]:
                        case "fails":
                            return await self.follow("fail", job)
                        case {"result": result, **receipt}:
                            return EffectApplied(result, **receipt)
                        case {"unknown": True, **receipt}:
                            return EffectUnknown(**receipt)
                        case absent:
                            return absent

                results.append(await (steps or job).step_external(name, partial(supply, "lookup"), partial(supply, "dispatch")))
            case {"commit": str(name)}:

                async def write(*given: object) -> object:
                    await ask(name)
                    assert given[-1] is connection
                    return word.get("returns")

                transaction = Transaction(word)
                connection = self.connect(AsyncConnection, transaction, transaction.answer)
                if name == "completion":
                    await job.complete_in_transaction(connection, write)
                else:
                    results.append(await job.step_in_transaction(name, connection, write))
            case {"sleep": str(duration)}:
                try:
                    await job.sleep(span(duration))
                except asyncio.CancelledError:
                    reasons.append(job.cancellation)
                    raise
            case {"wait": str(name), "timeout": str(timeout)}:
                try:
                    results.append({"signal": await job.wait(name, timeout=span(timeout))})
                except TimeoutError:
                    results.append("timeout")
            case {"answers": {"retry": {"delay": str(delay)}}}:
                return Retry(span(delay))
            case {"answers": {"failed": reason}}:
                return Failed(**reason)
            case _:
                pytest.fail(f"The contract holds an unknown word {word}")
        return None


# --- [OPERATIONS] -----------------------------------------------------------------------


def span(text: str) -> timedelta:
    """Read a duration as the protocol writes it."""
    return timedelta(microseconds=int(text.removesuffix("us")))


def stated(value: Any) -> Any:
    """Reduce each reason to the fact of the contract it holds, as every language adds words of its own."""
    match value:
        case {"reason": str(reason), **fields}:
            return {**fields, "reason": next((fact for fact in CONTRACT["reasons"] if fact in reason), reason)}
        case {**fields}:
            return {name: stated(field) for name, field in fields.items()}
        case [*rows]:
            return [stated(row) for row in rows]
        case _:
            return value


def delivery(line: Any) -> str:
    """Return the delivery a line is about."""
    match line:
        case {"call": {"delivery": str(token)}} | {"end": {"delivery": str(token)}} | {"complete": {"delivery": str(token)}}:
            return token
        case _:
            return ""


def exchanged(turns: Sequence[Sequence[Any]]) -> list[list[Any]]:
    """Order the lines of each turn by delivery, as independent handlers write in any order."""
    return [sorted(stated(turn), key=delivery) for turn in turns]


def expected(row: Mapping[str, Any]) -> list[list[Any]]:
    """Return what the engine of a row is sent, from the opening line on."""
    opening = CONTRACT["opening"]
    source = opening["source"] | {name: row[name] for name in ("group",) if name in row}
    worker = opening["worker"] | {name: row[name] for name in ("schedules",) if name in row}
    return exchanged([[{**opening, "protocol": PROTOCOL, "source": source, "worker": worker}], *(turn["worker"] for turn in row["turns"] if turn["worker"])])


def failures(row: Mapping[str, Any]) -> int:
    """Count the attempts of a row that end with a reason, each of which the program has to be told."""
    outcomes = [line["complete"]["outcome"] for turn in row["turns"] for line in turn["worker"] if "complete" in line]
    return sum("reason" in outcome.get("retry", ()) for outcome in outcomes if isinstance(outcome, dict))


def refusal(schema: Mapping[str, Any] | None, payload: object) -> str | None:
    """Return why a send refuses a payload before its connection gets a statement."""
    sender = QueueSender[Any](store="postgres", url=Secret("a"), pool_url=Secret("b"), name="uploads", tls=False, message=schema)
    try:
        send(cast("AsyncConnection[Any]", MagicMock(spec=AsyncConnection, adapters=adapters)), sender, payload).close()
    except ValueError as error:
        return str(error)
    return None


def places(table: Mapping[str, Any], refusals: Sequence[str | None]) -> list[bool]:
    """Tell for each refused payload whether its refusal names the place at fault, or the field below it."""
    return [
        text is not None and text.split(": ")[1] in {f"payload{refused['path']}", f"payload{refused['path']}/{refused.get('field')}"} for refused, text in zip(table["refused"], refusals, strict=True)
    ]


# --- [FIXTURES] -------------------------------------------------------------------------


@pytest.fixture(scope="module")
def played(dotnet: Callable[..., Any], tmp_path_factory: pytest.TempPathFactory) -> Mapping[str, tuple[Path, Mapping[str, Any]]]:
    """Play all rows at once in one C# program, and return the folder and the observations of each."""
    folders = [tmp_path_factory.mktemp("exchange") for _ in SCENARIOS]
    for row, folder in zip(SCENARIOS, folders, strict=True):
        (folder / "internal").write_bytes((SDKS / "engine.js").read_bytes())
        (folder / "work.json").write_text(json.dumps(row), encoding="utf-8")
    observed = dotnet("contract", SDKS / "jobs.json", *folders)
    return {row["name"]: (folder, seen) for row, folder, seen in zip(SCENARIOS, folders, observed, strict=True)}


# --- [TESTS] ----------------------------------------------------------------------------

# --- [CONTRACT]


@pytest.mark.parametrize(
    ("row", "factory"),
    [
        *(pytest.param(row, None, id=row["name"]) for row in SCENARIOS),
        *(pytest.param(row, asyncio.eager_task_factory, id=f"{row['name']}, in eager tasks") for row in SCENARIOS if "together" in json.dumps(row)),
    ],
)
def test_a_python_worker_keeps_the_contract(
    tmp_path: Path,
    script: Callable[..., Engine],
    answers: Callable[[Path], list[list[Any]]],
    connection: Callable[..., Any],
    caplog: pytest.LogCaptureFixture,
    monkeypatch: pytest.MonkeyPatch,
    row: Mapping[str, Any],
    factory: Callable[..., asyncio.Task[None]] | None,
) -> None:
    """Handle each delivery by the words of its payload."""
    opening, play = CONTRACT["opening"], Play(connection)
    settings = opening["worker"]
    for name, value in (settings["origin"] | {name: settings[name] for name in ("replica",) if name in settings}).items():
        monkeypatch.setenv(f"ZIRBANA_{name.upper()}", value)
    retry = settings["retry"]
    options = WorkerOptions(
        engine=script(**row),
        shutdown=play.shutdown,
        slots=opening["slots"],
        timeout=span(settings["timeout"]),
        grace_period=span(settings["grace_period"]),
        retry={**retry, "initial": span(retry["initial"]), "cap": span(retry["cap"])},
        version=settings["version"],
    )
    match row:
        case {"group": {"name": str(name), "from": {"at": int(position)}}}:
            app, _, group = name.partition("/")
            working = subscribe(Stream(app=app, **SOURCE), group, play.handle, from_=position, **options)
        case _:
            working = work(QueueReceiver(**SOURCE), play.handle, schedules=row.get("schedules", ()), **options)
    with asyncio.Runner() as runner, pytest.raises(RuntimeError) if "fails" in row else nullcontext():
        runner.get_loop().set_task_factory(factory)
        runner.run(working)

    assert exchanged(answers(tmp_path)) == expected(row)
    assert play.observed == {name: row.get(name, []) for name in play.observed}
    assert len([record for record in caplog.records if record.name == jobs.__name__]) == failures(row)
    with pytest.raises(ChildProcessError):
        os.waitpid(int((tmp_path / "pid").read_text(encoding="utf-8")), os.WNOHANG)


@pytest.mark.parametrize("row", [pytest.param(row, id=row["name"]) for row in SCENARIOS])
def test_a_csharp_worker_keeps_the_contract(played: Mapping[str, tuple[Path, Mapping[str, Any]]], answers: Callable[[Path], list[list[Any]]], row: Mapping[str, Any]) -> None:
    """Compare what one program did with every row."""
    folder, observed = played[row["name"]]

    assert exchanged(answers(folder)) == expected(row)
    assert observed == {**{name: row.get(name, []) for name in ("reasons", "effects", "results", "caught")}, "failed": row.get("fails", False), "reported": failures(row)}


# --- [MESSAGES]


@pytest.mark.parametrize("table", [pytest.param(table, id=table["name"]) for table in MESSAGES])
def test_a_send_refuses_in_python_what_no_worker_would_take(table: Mapping[str, Any]) -> None:
    """Name the place of each refused payload, and admit the others."""
    assert places(table, [refusal(table["schema"], refused["payload"]) for refused in table["refused"]]) == [True] * len(table["refused"])
    assert [refusal(table["schema"], payload) for payload in table["admitted"]] == [None] * len(table["admitted"])


def test_a_send_refuses_in_csharp_what_no_worker_would_take(dotnet: Callable[..., Any]) -> None:
    """Name the place of each refused payload, and admit the others."""
    found = dotnet("messages", SDKS / "messages.json")

    assert [(places(table, seen["refused"]), seen["admitted"]) for table, seen in zip(MESSAGES, found, strict=True)] == [
        ([True] * len(table["refused"]), [None] * len(table["admitted"])) for table in MESSAGES
    ]


def test_a_send_tells_in_csharp_whole_numbers_by_their_digits(dotnet: Callable[..., Any], tmp_path: Path) -> None:
    """Refuse a fraction that a double rounds away, and admit whole numbers with a point or an exponent."""
    (tmp_path / "messages.json").write_text('[{"schema": {"type": "integer"}, "admitted": [1.0, 12.50e1, 1E+400], "refused": [{"payload": 9007199254740992.5}]}]', encoding="utf-8")
    (found,) = dotnet("messages", tmp_path / "messages.json")

    assert (found["admitted"], [text is None for text in found["refused"]]) == ([None] * 3, [False])


def test_a_csharp_type_is_sent_as_deep_as_a_worker_reads_it(dotnet: Callable[..., Any]) -> None:
    """Write a payload past the 64 levels at which .NET stops unless told otherwise."""
    assert dotnet("nested", "120") == "admitted"


def test_a_payload_deeper_than_a_worker_reads_is_refused_in_csharp_whatever_its_options_state(dotnet: Callable[..., Any]) -> None:
    """Write 200 levels under options that allow 1000, past what the validator reads."""
    assert dotnet("nested", "200", "1000").startswith("Cannot send to uploads: payload: ")


def test_a_payload_too_deep_to_be_checked_is_refused_with_its_queue() -> None:
    """Nest more lists than the validator reads, which it reports without a place."""
    deep = reduce(lambda inner, _: [inner], range(200), list[Any]())

    assert (refusal({"type": "array"}, deep) or "").startswith("Cannot send to uploads: ")


@pytest.mark.parametrize("schema", [pytest.param(None, id="undeclared"), pytest.param({"type": "array", "items": {"type": "number"}}, id="declared")])
@pytest.mark.parametrize("number", [math.nan, math.inf, -math.inf])
def test_a_number_that_json_cannot_hold_never_reaches_the_transaction(schema: Mapping[str, Any] | None, number: float) -> None:
    """Refuse what Python writes as a word, in a message and in a signal."""
    connection = cast("AsyncConnection[Any]", MagicMock(spec=AsyncConnection, adapters=adapters))

    assert refusal(schema, (0.5, number)) is not None
    assert refusal(schema, (0.5, 1)) is None
    with pytest.raises(ValueError, match="JSON"):
        jobs.signal(connection, QueueReceiver(**SOURCE), "approved", {"score": number}).close()


def test_a_csharp_program_hears_of_every_value_that_is_not_of_its_type(dotnet: Callable[..., Any], tmp_path: Path, script: Callable[..., Engine], answers: Callable[[Path], list[list[Any]]]) -> None:
    """Deliver a declared type and another one, and a result and a signal of an earlier release that the handler passes over."""

    def delivered(job: str, payload: object) -> dict[str, Any]:
        return {"work": {**DELIVERED["work"], "id": job, "delivery": job, "payload": payload}}

    def stale(job: str, request: int, value: object) -> dict[str, Any]:
        return {"answer": {"delivery": job, "request": request, "value": {"recorded": value}}}

    script(
        turns=[
            {"engine": [delivered("typed", {"card": "4242"})], "worker": [None]},
            {"engine": [delivered("other", ["4242"])], "worker": [None]},
            {"engine": [delivered("stale", {"card": "stale"})], "worker": [None]},
            {"engine": [stale("stale", 1, {"reserved": 7})], "worker": [None, None]},
            {"engine": [stale("stale", 2, {"signal": {"reserved": 7}})], "worker": [None, None]},
            {"engine": ["shutdown"], "worker": []},
        ]
    )

    assert dotnet("typed", tmp_path) == {"cards": ["4242", "stale"], "refused": 1, "reported": ["other", "stale"]}
    sent = answers(tmp_path)[1:]
    settled = {line["complete"]["delivery"]: line["complete"]["outcome"] for turn in sent for line in turn if "complete" in line}
    assert {job: outcome if isinstance(outcome, str) else [*outcome] for job, outcome in settled.items()} == {"typed": "completed", "other": ["retry"], "stale": ["retry"]}
    assert ["failure" in line["end"] for turn in sent for line in turn if "end" in line] == [True, True]


# --- [TRANSACTIONS]


@pytest.mark.parametrize(
    ("savepoint", "status", "writes"),
    [
        pytest.param("outer", AsyncTransaction.Status.COMMITTED, 0, id="savepoint"),
        pytest.param(None, AsyncTransaction.Status.FAILED, 1, id="connection-closed-before-commit"),
        pytest.param(None, AsyncTransaction.Status.ROLLED_BACK_EXPLICITLY, 1, id="rollback"),
    ],
)
def test_a_delivery_cannot_complete_without_a_commit(
    tmp_path: Path, script: Callable[..., Engine], answers: Callable[[Path], list[list[Any]]], connection: Callable[..., Any], savepoint: str | None, status: AsyncTransaction.Status, writes: int
) -> None:
    """Refuse a transaction of the app around this one, and one that ended without sending COMMIT."""
    write, transaction = AsyncMock(), Transaction({}, savepoint, status)

    async def handler(job: Job) -> None:
        with suppress(RuntimeError):
            await job.complete_in_transaction(connection(AsyncConnection, transaction, transaction.answer), write)

    engine = script(turns=[{"engine": [DELIVERED], "worker": [None]}, {"engine": [OPENED], "worker": [None, None]}, {"engine": ["shutdown"], "worker": []}])
    asyncio.run(work(QueueReceiver(**SOURCE), handler, engine=engine, shutdown=asyncio.Event()))

    assert write.await_count == writes
    assert "failure" in answers(tmp_path)[-1][0]["end"]


def test_a_pause_that_the_effect_of_a_step_reaches_is_refused_and_fails_the_step(tmp_path: Path, script: Callable[..., Engine], answers: Callable[[Path], list[list[Any]]]) -> None:
    """Sleep through the job of the handler, which the steps given to an effect cannot do and a closure can."""

    async def handler(job: Job) -> None:
        await job.step("order", lambda _: job.sleep(timedelta(hours=1)))

    refused = {"refused": {"delivery": "a1", "request": 2, "reason": CONTRACT["failure"]}}
    turns = [{"engine": [DELIVERED], "worker": [None]}, {"engine": [OPENED], "worker": [None]}, {"engine": [refused], "worker": [None, None, None]}, {"engine": ["shutdown"], "worker": []}]
    asyncio.run(work(QueueReceiver(**SOURCE), handler, engine=script(turns=turns), shutdown=asyncio.Event()))

    asked, ended = answers(tmp_path)[2:]
    assert asked[0]["call"]["action"] == {"open": {"within": 1, "operation": {"sleep": {"duration": "3600000000us"}}}}
    assert [(line["end"]["request"], "failure" in line["end"]) for line in ended if "end" in line] == [(2, True), (1, True)]
    assert [*ended[-1]["complete"]["outcome"]] == ["retry"]


# --- [RECOVERY]


def test_a_result_of_an_earlier_release_fails_its_step_without_repeating_the_charge(tmp_path: Path, script: Callable[..., Engine], answers: Callable[[Path], list[list[Any]]]) -> None:
    """Decode what the engine recorded, and refuse its shape."""
    recorded = {"answer": {"delivery": "a1", "request": 1, "value": {"recorded": {"cents": 7}}}}
    charge = AsyncMock()

    def amount(value: Any) -> int:
        return int(value["amount"])

    async def handler(job: Job) -> None:
        await job.step("charge", charge, decode=amount)

    engine = script(turns=[{"engine": [DELIVERED], "worker": [None]}, {"engine": [recorded], "worker": [None, None]}, {"engine": ["shutdown"], "worker": []}])
    asyncio.run(work(QueueReceiver(**SOURCE), handler, engine=engine, shutdown=asyncio.Event()))

    charge.assert_not_awaited()
    ended, settled = answers(tmp_path)[-1]
    assert ("failure" in ended["end"], [*settled["complete"]["outcome"]]) == (True, ["retry"])


def test_a_charge_whose_result_json_cannot_hold_keeps_its_receipt(tmp_path: Path, script: Callable[..., Engine], answers: Callable[[Path], list[list[Any]]]) -> None:
    """Record what identifies the charge at its supplier, and raise the rest."""
    kept = {"answer": {"delivery": "a1", "request": 1, "value": {"opened": {"key": "charge", "unknown": True, "receipt": "ch_1"}}}}
    unknown: list[EffectUnknownError] = []

    async def handler(job: Job) -> None:
        try:
            await job.step_external("charge", AsyncMock(), AsyncMock(return_value=EffectApplied(object(), "ch_1")))
        except EffectUnknownError as error:
            unknown.append(error)

    turns = [{"engine": [DELIVERED], "worker": [None]}, {"engine": [OPENED], "worker": [None]}, {"engine": [OPENED], "worker": [None]}, {"engine": [kept], "worker": [None, None]}]
    asyncio.run(work(QueueReceiver(**SOURCE), handler, engine=script(turns=[*turns, {"engine": ["shutdown"], "worker": []}]), shutdown=asyncio.Event()))

    assert answers(tmp_path)[3][0]["call"]["action"] == {"record": {"receipt": "ch_1"}}
    assert [(error.key, error.receipt) for error in unknown] == [("charge", "ch_1")]


@pytest.mark.parametrize(
    "error",
    [
        CommitUnknownError("a", "a1"),
        EffectUnknownError("charge", "ch_1"),
        OperationError("apply", os.EX_TEMPFAIL, "no reply", {"id": "0198c0de-6f1a-7c3e-9b2d-5a4f3e2d1c0b"}),
        FixtureError(-32603, "refused", "server"),
    ],
    ids=lambda error: type(error).__name__,
)
def test_a_failure_from_another_process_still_identifies_what_to_recover(error: Exception) -> None:
    """Carry each outcome over a process boundary, as a process pool does."""
    received = ForkingPickler.loads(ForkingPickler.dumps(error))

    assert (type(received), vars(received)) == (type(error), vars(error))


# --- [CANCELLATION]


@pytest.mark.parametrize(
    ("requests", "reply", "status"),
    [
        pytest.param(2, [], None, id="in-one-turn"),
        pytest.param(1, [{"revoke": {"delivery": "a1", "reason": "shutdown"}}], None, id="during-the-drain"),
        pytest.param(1, [{"cancel": {"delivery": "a1", "reason": "timeout"}}, "shutdown"], os.EX_TEMPFAIL, id="after-the-engine-failed"),
    ],
)
def test_a_second_cancellation_kills_the_engine_and_waits_for_the_cleanup(tmp_path: Path, script: Callable[..., Engine], requests: int, reply: list[object], status: int | None) -> None:
    """Cancel from the handler and again from its cleanup, and keep a failure of the engine as the cause."""
    engine = script(turns=[{"engine": [DELIVERED], "worker": ["shutdown"]}, {"engine": reply, "worker": []}], status=status)
    cleaned: list[str] = []
    previous = signal.getsignal(signal.SIGTERM)

    def process() -> int:
        return int((tmp_path / "pid").read_text(encoding="utf-8"))

    def await_exit() -> None:
        with suppress(ChildProcessError):
            os.waitid(os.P_PID, process(), os.WEXITED | os.WNOWAIT)

    async def handler(job: Job) -> None:
        for _ in range(requests):
            worker.cancel()
        try:
            await asyncio.Event().wait()
        finally:
            if status is not None:
                await_exit()
            worker.cancel()
            await asyncio.sleep(0)
            cleaned.append(job.delivery)

    with asyncio.Runner() as runner:
        worker = runner.get_loop().create_task(work(QueueReceiver(**SOURCE), handler, engine=engine))
        with pytest.raises(asyncio.CancelledError) as cancelled:
            runner.get_loop().run_until_complete(worker)
    assert (cleaned, isinstance(cancelled.value.__cause__, RuntimeError)) == (["a1"], status is not None)
    assert signal.getsignal(signal.SIGTERM) is previous
    with pytest.raises(ChildProcessError):
        os.waitpid(process(), os.WNOHANG)


def test_the_first_sigterm_drains_and_leaves_the_second_to_the_program(tmp_path: Path, script: Callable[..., Engine], answers: Callable[[Path], list[list[Any]]]) -> None:
    """Start a worker while another drains, which takes no job, and one after both have ended, which would."""
    left: list[object] = []
    late = MagicMock(spec=Engine)
    late.start_async.side_effect = FileNotFoundError

    async def handler(_: Job) -> None:
        signal.raise_signal(signal.SIGTERM)
        try:
            await work(QueueReceiver(**SOURCE), AsyncMock(), engine=late)
            await asyncio.Event().wait()
        finally:
            left.append(signal.getsignal(signal.SIGTERM))

    revoked = {"revoke": {"delivery": "a1", "reason": "shutdown"}}
    asyncio.run(work(QueueReceiver(**SOURCE), handler, engine=script(turns=[{"engine": [DELIVERED], "worker": ["shutdown"]}, {"engine": [revoked, "shutdown"], "worker": []}])))

    late.start_async.assert_not_awaited()
    assert (left, answers(tmp_path)[1:]) == ([signal.SIG_DFL], [["shutdown"]])
    with pytest.raises(FileNotFoundError):
        asyncio.run(work(QueueReceiver(**SOURCE), AsyncMock(), engine=late))


def test_a_worker_hears_of_a_sigterm_that_its_program_handles(tmp_path: Path, script: Callable[..., Engine], answers: Callable[[Path], list[list[Any]]]) -> None:
    """Drain at the signal, and leave it to the handler of the program as well."""
    handled = list[int]()

    async def handler(_: Job) -> None:
        signal.raise_signal(signal.SIGTERM)
        await asyncio.sleep(0)

    turns = [{"engine": [DELIVERED], "worker": [None, None]}, {"engine": ["shutdown"], "worker": []}]
    previous = signal.signal(signal.SIGTERM, lambda number, _: handled.append(number))
    try:
        asyncio.run(work(QueueReceiver(**SOURCE), handler, engine=script(turns=turns)))
    finally:
        signal.signal(signal.SIGTERM, previous)

    assert handled == [signal.SIGTERM]
    assert "shutdown" in answers(tmp_path)[1]


# --- [FAILURES]


def test_an_engine_that_ends_before_it_reads_fails_the_worker(tmp_path: Path) -> None:
    """Lose the opening line to a program that has already gone."""
    with pytest.raises(RuntimeError, match="status 1"):
        asyncio.run(work(QueueReceiver(**SOURCE), AsyncMock(), engine=Engine(directory=tmp_path, executable="false")))


def test_a_csharp_program_hears_what_a_step_beside_a_pause_threw(dotnet: Callable[..., Any], tmp_path: Path, script: Callable[..., Engine]) -> None:
    """Refuse the pause after the step failed, as the engine does, and find the exception of the step behind the refusal."""
    refused = {"refused": {"delivery": "a1", "request": 2, "reason": "step `charge` is unfinished"}}
    script(turns=[{"engine": [DELIVERED], "worker": [None, None]}, {"engine": [OPENED], "worker": [None]}, {"engine": [refused], "worker": [None, None]}, {"engine": ["shutdown"], "worker": []}])

    assert dotnet("beside", tmp_path) == [True]


def test_a_failure_that_a_csharp_program_cannot_report_ends_its_worker(dotnet: Callable[..., Any], tmp_path: Path, script: Callable[..., Engine], answers: Callable[[Path], list[list[Any]]]) -> None:
    """Throw from the handler and from the report of it, and leave the delivery to the engine."""
    script(turns=[{"engine": [DELIVERED], "worker": [None]}, {"engine": ["shutdown"], "worker": []}])

    assert dotnet("unreported", tmp_path) == ["handler", "report"]
    assert answers(tmp_path)[1:] == [[]]
