"""Hold the queue worker to the exchanges that every language shares, and to its own cancellation."""

import asyncio
from asyncio.subprocess import Process
from collections.abc import Awaitable, Callable, Mapping, Sequence
from contextlib import nullcontext, suppress
from dataclasses import dataclass, field
from datetime import timedelta
from functools import partial
import json
import os
from pathlib import Path
from selectors import DefaultSelector, SelectorKey
import shutil
from typing import Any, Final, IO, Literal, override
import pytest
from zirbana.engine import Engine
from zirbana.jobs import Job, work

# --- [FIXTURES] -------------------------------------------------------------------------

SDKS: Final = Path(__file__).parents[2]
CONTRACT: Final[Mapping[str, Any]] = json.loads((SDKS / "jobs.json").read_text(encoding="utf-8"))
DELIVERY: Final[Mapping[str, Any]] = CONTRACT["served"][0]["turns"][0]["engine"][0]


@dataclass(frozen=True, slots=True, kw_only=True)
class Receiver:
    """A PostgreSQL queue with receiver access."""

    name: str
    url: str
    pool_url: str
    store: str = "postgres"
    role: Literal["receiver"] = "receiver"


@dataclass(frozen=True, kw_only=True)
class Scripted(Engine):
    """An engine that plays one exchange from its directory, and the processes it started."""

    folder: Path
    started: list[Process] = field(default_factory=list)

    @classmethod
    def playing(cls, folder: Path, exchange: Mapping[str, object]) -> Scripted:
        """Write the exchange beside the program that plays it."""
        shutil.copyfile(SDKS / "engine.js", folder / "internal")
        (folder / "work").write_text(json.dumps(exchange), encoding="utf-8")
        return cls(directory=folder, executable="node", folder=folder)

    @override
    async def start_async(self, *arguments: str, stdin: int | IO[bytes] | None = None, stdout: int | IO[bytes] | None = None, stderr: int | IO[bytes] | None = None) -> Process:
        """Keep the process that the worker starts."""
        self.started.append(await Engine.start_async(self, *arguments, stdin=stdin, stdout=stdout, stderr=stderr))
        return self.started[-1]

    @property
    def answers(self) -> list[Any]:
        """The worker's lines, grouped by the turn that asked for them."""
        return [json.loads(line) for line in (self.folder / "answers").read_text(encoding="utf-8").splitlines()]

    @property
    def left_running(self) -> bool:
        """Whether a started process has yet to be reaped."""
        return any(process.returncode is None for process in self.started)


class IdleSelector(DefaultSelector):
    """Set an event once the loop has no callback or input left to serve."""

    idle: asyncio.Event | None = None

    @override
    def select(self, timeout: float | None = None) -> list[tuple[SelectorKey, int]]:
        """Poll while an event waits for the loop to become idle."""
        ready = super().select(timeout if self.idle is None else 0)
        if self.idle is not None and timeout is None and not ready:
            self.idle.set()
            self.idle = None
        return ready


async def working(engine: Engine, handler: Callable[[Job], Awaitable[None]], shutdown: asyncio.Event | None = None) -> None:
    """Run the worker with the options that the contract's opening states."""
    opening = CONTRACT["opening"]
    settings = opening["worker"]

    def span(text: str) -> timedelta:
        return timedelta(microseconds=int(text.removesuffix("us")))

    await work(
        Receiver(**opening["source"]),
        handler,
        engine=engine,
        shutdown=shutdown,
        slots=opening["slots"],
        handler_timeout=span(settings["timeout"]),
        retry={**settings["retry"], "initial": span(settings["retry"]["initial"]), "cap": span(settings["retry"]["cap"])},
        version=settings["version"],
    )


def settled(answer: Any) -> object:
    """Spell out an answer of the contract as the worker's line."""
    return answer if isinstance(answer, str) else {"complete": {**answer, "outcome": CONTRACT["outcomes"][answer["outcome"]]}}


def unordered(turns: Sequence[Sequence[object]]) -> list[list[object]]:
    """Forget the order of lines within a turn, which the protocol leaves open."""
    return [sorted(turn, key=partial(json.dumps, sort_keys=True)) for turn in turns]


# --- [TESTS] ----------------------------------------------------------------------------


@pytest.mark.parametrize("factory", [pytest.param(None, id="scheduled"), pytest.param(asyncio.eager_task_factory, id="eager")])
@pytest.mark.parametrize("row", [pytest.param(row, id=row["name"]) for row in (*CONTRACT["served"], *CONTRACT["faulted"])])
def test_the_worker_keeps_the_contract(tmp_path: Path, caplog: pytest.LogCaptureFixture, row: Mapping[str, Any], factory: Callable[..., asyncio.Task[None]] | None) -> None:
    """Follow the words of each payload, one list for each attempt."""
    engine, shutdown = Scripted.playing(tmp_path, row), asyncio.Event()
    raised: list[Exception] = []
    reasons: list[str] = []

    async def handler(job: Job) -> None:
        payload: Any = job.payload
        words = payload[job.attempt - 1]
        if "stop" in words:
            shutdown.set()
        if "fail" in words:
            raised.append(ConnectionRefusedError(CONTRACT["failure"]))
            raise raised[-1]
        if "hold" in words or "absorb" in words:
            try:
                await asyncio.Event().wait()
            except asyncio.CancelledError as cancelled:
                reasons.append(str(cancelled))
                if "hold" in words:
                    raise

    with asyncio.Runner() as runner, pytest.raises(RuntimeError) if row.get("fails") else nullcontext():
        runner.get_loop().set_task_factory(factory)
        runner.run(working(engine, handler, shutdown))

    expected = [[settled(answer) for answer in turn["worker"]] for turn in row["turns"] if turn["worker"]]
    assert unordered(engine.answers) == unordered([[CONTRACT["opening"]], *expected])
    assert reasons == row.get("reasons", [])
    assert [record.exc_info and record.exc_info[1] for record in caplog.records if record.name == work.__module__] == raised
    assert not engine.left_running


@pytest.mark.parametrize(
    ("requests", "reply"),
    [
        pytest.param(2, [], id="same-turn"),
        pytest.param(1, [{"cancel": {"id": "a", "delivery": "a1", "attempt": 1, "reason": "shutdown"}}], id="during-drain"),
        pytest.param(1, ["shutdown"], id="after-acknowledgement"),
    ],
)
def test_second_cancellation_stops_an_engine_that_ignores_shutdown(tmp_path: Path, requests: int, reply: list[object]) -> None:
    """Cancel on entry and again from cleanup, which starts once the engine answers the first request."""
    engine = Scripted.playing(tmp_path, {"turns": [{"engine": [DELIVERY], "worker": ["shutdown"]}, {"engine": reply, "worker": []}], "status": None})

    async def handler(_job: Job) -> None:
        for _ in range(requests):
            worker.cancel()
        try:
            await asyncio.Event().wait()
        finally:
            worker.cancel()

    with asyncio.Runner() as runner:
        worker = runner.get_loop().create_task(working(engine, handler))
        with pytest.raises(asyncio.CancelledError) as cancelled:
            runner.get_loop().run_until_complete(worker)
    assert cancelled.value.__cause__ is None
    assert not engine.left_running


def test_repeated_cancellation_waits_for_cleanup_and_keeps_the_engine_failure(tmp_path: Path) -> None:
    """Hold cleanup until the engine has exited and the worker has nothing else to do."""
    cancel = {"cancel": {"id": "a", "delivery": "a1", "attempt": 1, "reason": "timeout"}}
    engine = Scripted.playing(tmp_path, {"turns": [{"engine": [DELIVERY], "worker": ["shutdown"]}, {"engine": [cancel, "shutdown"], "worker": []}], "status": 75})
    selector = IdleSelector()
    cleaned: list[str] = []

    def interrupted() -> asyncio.Event:
        """Cancel the worker while its engine has exited but remains unreaped."""
        with suppress(ChildProcessError):
            os.waitid(os.P_PID, engine.started[0].pid, os.WEXITED | os.WNOWAIT)
        worker.cancel()
        selector.idle = asyncio.Event()
        return selector.idle

    async def handler(job: Job) -> None:
        worker.cancel()
        try:
            await asyncio.Event().wait()
        finally:
            await interrupted().wait()
            cleaned.append(job.delivery)

    with asyncio.Runner(loop_factory=lambda: asyncio.SelectorEventLoop(selector)) as runner:
        worker = runner.get_loop().create_task(working(engine, handler))
        with pytest.raises(asyncio.CancelledError) as cancelled:
            runner.get_loop().run_until_complete(worker)
    assert cleaned == ["a1"]
    assert "75" in str(cancelled.value.__cause__)
