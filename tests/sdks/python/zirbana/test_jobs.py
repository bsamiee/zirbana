"""Hold the worker to the exchanges every language shares, and to the cancellation and signals of its own program."""

import asyncio
from collections.abc import Awaitable, Callable, Mapping
from contextlib import nullcontext, suppress
from dataclasses import dataclass
from datetime import timedelta
from functools import partial
import json
import os
from pathlib import Path
import signal
from typing import Any, ClassVar, Final, Literal, Never
import pytest
from zirbana.engine import Engine
from zirbana.jobs import Failed, Job, PROTOCOL, Retry, subscribe, work

# --- [FIXTURES] -------------------------------------------------------------------------

SDKS: Final = Path(__file__).parents[2]
CONTRACT: Final[Mapping[str, Any]] = json.loads((SDKS / "jobs.json").read_text(encoding="utf-8"))
RAISED: Final = {"failed": f"ConnectionRefusedError: {CONTRACT['failure']}", "refused": f"RuntimeError: {CONTRACT['failure']}"}
OUTCOMES: Final = {**CONTRACT["outcomes"], **{name: {"retry": {"delay": None, "reason": reason}} for name, reason in RAISED.items()}}
DELIVERED: Final = {"work": {"id": "a", "delivery": "a1", "attempt": 1, "enqueued": "2026-12-24T08:00:01Z", "headers": {}, "payload": None}}


@dataclass(frozen=True, slots=True, kw_only=True)
class Receiver:
    """A PostgreSQL queue with receiver access."""

    name: str
    url: str
    pool_url: str
    role: ClassVar[Literal["receiver"]] = "receiver"


@dataclass(frozen=True, slots=True, kw_only=True)
class Stream:
    """A stream of the app that reads it."""

    name: str
    url: str
    pool_url: str
    app: str = "media"


def span(text: str) -> timedelta:
    """Read a duration as the protocol writes it."""
    return timedelta(microseconds=int(text.removesuffix("us")))


def scripted(folder: Path, **exchange: object) -> Engine:
    """Return an engine that plays an exchange and notes its process and the answers to each of its turns."""
    note = "import { writeFileSync } from 'node:fs';\nwriteFileSync('pid', String(process.pid));\n"
    (folder / "internal").write_text(note + (SDKS / "engine.js").read_text(encoding="utf-8"), encoding="utf-8")
    (folder / "work.json").write_text(json.dumps(exchange), encoding="utf-8")
    return Engine(directory=folder, executable="node")


def answers(folder: Path) -> list[list[Any]]:
    """Return what the engine noted, the opening line first."""
    return [json.loads(line) for line in (folder / "answers").read_text(encoding="utf-8").splitlines()]


def process(folder: Path) -> int:
    """Return the process the engine ran in."""
    return int((folder / "pid").read_text(encoding="utf-8"))


def await_exit(folder: Path) -> None:
    """Block the loop until the engine has exited, and leave it unreaped."""
    with suppress(ChildProcessError):
        os.waitid(os.P_PID, process(folder), os.WEXITED | os.WNOWAIT)


async def working(engine: Engine, handler: Callable[[Job], Awaitable[Retry | Failed | None]], shutdown: asyncio.Event | None = None) -> None:
    """Run a worker as the opening line of the contract states it."""
    opening = CONTRACT["opening"]
    settings, retry = opening["worker"], opening["worker"]["retry"]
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


# --- [TESTS] ----------------------------------------------------------------------------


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
                    await asyncio.sleep(0)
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

    def told(turn: list[Any]) -> list[str]:
        return sorted(json.dumps(stated(answer), sort_keys=True) for answer in turn)

    with asyncio.Runner() as runner, pytest.raises(RuntimeError, match="Last read") if "fails" in row else nullcontext():
        runner.get_loop().set_task_factory(factory)
        runner.run(working(scripted(tmp_path, **row), handler, shutdown))

    assert observed == {name: row.get(name, []) for name in observed}
    assert [record.exc_info[1] for record in caplog.records if record.name == work.__module__ and isinstance(record.exc_info, tuple)] == raised
    assert list(map(told, answers(tmp_path))) == [told(turn) for turn in ([{"protocol": PROTOCOL, **CONTRACT["opening"]}], *(turn["worker"] for turn in row["turns"])) if turn]
    with pytest.raises(ChildProcessError):
        os.waitpid(process(tmp_path), os.WNOHANG)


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

    async def handler(job: Job) -> None:
        for _ in range(requests):
            worker.cancel()
        try:
            await asyncio.Event().wait()
        finally:
            if status is not None:
                await_exit(tmp_path)
            worker.cancel()
            for _ in range(100):
                await asyncio.sleep(0)
            cleaned.append(job.delivery)

    with asyncio.Runner() as runner:
        worker = runner.get_loop().create_task(working(engine, handler))
        with pytest.raises(asyncio.CancelledError) as cancelled:
            runner.get_loop().run_until_complete(worker)
    assert cleaned == ["a1"]
    assert ("None" if status is None else f"status {status}") in str(cancelled.value.__cause__)
    with pytest.raises(ChildProcessError):
        os.waitpid(process(tmp_path), os.WNOHANG)


def test_the_first_sigterm_drains_and_leaves_the_second_to_the_program(tmp_path: Path) -> None:
    """Raise the signal in a handler, which then finishes its job."""
    engine = scripted(tmp_path, turns=[{"engine": [DELIVERED], "worker": ["shutdown", None]}, {"engine": ["shutdown"], "worker": []}])
    left: list[object] = []

    async def handler(_: Job) -> None:
        signal.raise_signal(signal.SIGTERM)
        await asyncio.sleep(0.1)
        left.append(signal.getsignal(signal.SIGTERM))

    asyncio.run(working(engine, handler))

    assert left == [signal.SIG_DFL]
    assert [len(turn) for turn in answers(tmp_path)] == [1, 2]


@pytest.mark.parametrize(("outcome", "sent"), [pytest.param(None, "completed", id="completes"), pytest.param(Failed(), OUTCOMES["rejected"], id="fails")])
def test_a_handler_that_passes_over_a_failed_step_leaves_the_verdict_to_the_engine(tmp_path: Path, outcome: Failed | None, sent: object) -> None:
    """Return from a handler as if the step had passed."""
    turns = [{"engine": [DELIVERED], "worker": [None]}, {"engine": [{"recorded": {"delivery": "a1", "request": 1}}], "worker": [None, None]}, {"engine": ["shutdown"], "worker": []}]

    async def charge() -> None:
        await asyncio.sleep(0)
        raise ConnectionRefusedError(CONTRACT["failure"])

    async def handler(job: Job) -> Failed | None:
        with suppress(ConnectionRefusedError):
            await job.step("charge", charge)
        return outcome

    asyncio.run(working(scripted(tmp_path, turns=turns), handler, asyncio.Event()))

    assert answers(tmp_path)[-1] == [{"failed": {"delivery": "a1", "request": 1, "reason": RAISED["failed"]}}, {"complete": {"id": "a", "delivery": "a1", "outcome": sent}}]


def test_a_call_the_handler_gives_up_is_a_failed_one(tmp_path: Path) -> None:
    """Time out one step of a handler that then returns."""
    turns = [{"engine": [DELIVERED], "worker": [None, None, None]}, {"engine": ["shutdown"], "worker": []}]

    async def handler(job: Job) -> None:
        with suppress(TimeoutError):
            await asyncio.wait_for(job.step("charge", partial(asyncio.sleep, 0)), 0.01)

    asyncio.run(working(scripted(tmp_path, turns=turns), handler, asyncio.Event()))

    assert answers(tmp_path)[-1][1:] == [{"failed": {"delivery": "a1", "request": 1}}, {"complete": {"id": "a", "delivery": "a1", "outcome": "completed"}}]


def test_each_call_is_asked_for_as_the_handler_makes_it_and_the_end_waits_for_all(tmp_path: Path) -> None:
    """Gather an outer step with two inner ones, a step beside it, and a sleep."""

    def recorded(*requests: int, **result: object) -> list[object]:
        return [{"recorded": {"delivery": "a1", "request": request, **result}} for request in requests]

    def asked(request: int, name: str, **terms: object) -> object:
        return {"ask": {"delivery": "a1", "request": request, "operation": {"kind": "step", "name": name}, **terms}}

    turns: list[tuple[list[object], list[object]]] = [
        ([DELIVERED], [asked(1, "order"), asked(2, "audit"), {"ask": {"delivery": "a1", "request": 3, "operation": {"kind": "sleep", "name": "sleep"}, "delay": "1000000us"}}]),
        (recorded(1), [asked(4, "mail", within=1), asked(5, "charge", within=1)]),
        (recorded(5), [asked(5, "charge", within=1, result="charge")]),
        (recorded(4, 2), [asked(4, "mail", within=1, result="mail"), asked(2, "audit", result="audit")]),
        (recorded(5, 4, 2, result=7), [asked(1, "order", result=[7, 7])]),
        (recorded(1, 3, result=True), [{"complete": {"id": "a", "delivery": "a1", "outcome": "completed"}}]),
        (["shutdown"], []),
    ]

    async def handler(job: Job) -> None:
        async def effect(name: str) -> str:
            await asyncio.sleep(0)
            return name

        async def order() -> list[str]:
            return await asyncio.gather(*(job.step(name, partial(effect, name)) for name in ("mail", "charge")))

        await asyncio.gather(job.step("order", order), job.step("audit", partial(effect, "audit")), job.sleep(timedelta(seconds=1)))

    engine = scripted(tmp_path, turns=[{"engine": lines, "worker": requests} for lines, requests in turns])
    asyncio.run(working(engine, handler, asyncio.Event()))

    told = [sorted(json.dumps(line, sort_keys=True) for line in turn) for turn in answers(tmp_path)[1:]]
    assert told == [sorted(json.dumps(line, sort_keys=True) for line in requests) for _, requests in turns if requests]


def test_a_failure_leaves_the_step_beside_it_time_to_be_recorded(tmp_path: Path) -> None:
    """Fail one of two steps while the other still runs."""
    turns = [
        {"engine": [DELIVERED], "worker": [None, None]},
        {"engine": [{"recorded": {"delivery": "a1", "request": request}} for request in (1, 2)], "worker": [None, None]},
        {"engine": [{"recorded": {"delivery": "a1", "request": 2, "result": None}}], "worker": [None]},
        {"engine": ["shutdown"], "worker": []},
    ]

    async def handler(job: Job) -> None:
        async def charge() -> None:
            await asyncio.sleep(0)
            raise ConnectionRefusedError(CONTRACT["failure"])

        await asyncio.gather(job.step("charge", charge), job.step("mail", partial(asyncio.sleep, 0.01)))

    asyncio.run(working(scripted(tmp_path, turns=turns), handler, asyncio.Event()))

    assert answers(tmp_path)[2:] == [
        [{"failed": {"delivery": "a1", "request": 1, "reason": RAISED["failed"]}}, {"ask": {"delivery": "a1", "request": 2, "operation": {"kind": "step", "name": "mail"}, "result": None}}],
        [{"complete": {"id": "a", "delivery": "a1", "outcome": OUTCOMES["failed"]}}],
    ]


@pytest.mark.parametrize(("position", "sent"), [(12, {"at": 12}), ("end", "end")])
def test_a_consumer_reads_a_stream_with_the_group_of_its_app(tmp_path: Path, position: int | Literal["end"], sent: object) -> None:
    """Hand a record to its handler with its position, and print it without its payload and headers."""
    record = {"work": {**DELIVERED["work"], "position": 12, "payload": {"card": "4242"}}}
    engine = scripted(tmp_path, turns=[{"engine": [record], "worker": [None]}, {"engine": ["shutdown"], "worker": []}])
    read: list[object] = []

    async def handler(job: Job) -> None:
        await asyncio.sleep(0)
        read.extend((job.position, job.payload, "4242" in repr(job)))

    asyncio.run(subscribe(Stream(**CONTRACT["opening"]["source"]), "thumbnails", handler, position=position, engine=engine, shutdown=asyncio.Event()))

    assert read == [12, {"card": "4242"}, False]
    assert answers(tmp_path)[0][0]["source"]["group"] == {"name": "media/thumbnails", "from": sent}
