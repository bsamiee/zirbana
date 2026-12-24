"""Exercise delivery, cancellation and shutdown through the worker's standard streams."""

import asyncio
from collections.abc import Callable, Iterator
from contextlib import AbstractContextManager, nullcontext, suppress
from dataclasses import dataclass
import json
import os
from pathlib import Path
from selectors import DefaultSelector, SelectorKey
import sys
from textwrap import dedent
from typing import Literal, override
import pytest
from zirbana.engine import Engine
from zirbana.jobs import Job, work

# --- [FIXTURES] -------------------------------------------------------------------------


@dataclass(frozen=True, slots=True)
class Receiver:
    """A PostgreSQL queue with receiver access."""

    store: str = "postgres"
    name: str = "receipts"
    role: Literal["receiver"] = "receiver"
    url: str = "postgresql://worker@db.example:5432/studio"
    pool_url: str = "postgresql://worker@pool.example:6432/studio"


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


@pytest.fixture
def peer(tmp_path: Path) -> Iterator[Callable[[str], Engine]]:
    """Run a script as the engine after it reads the worker options, and fail the test if only an alarm ended it."""
    expired = tmp_path / "expired"

    def scripted(script: str) -> Engine:
        executable = tmp_path / "engine"
        prelude = dedent(f"""\
            #!{sys.executable}
            import json
            import os
            import signal
            import sys


            def expire(*_):
                open({str(expired)!r}, "x").close()
                os._exit(1)


            def emit(event):
                print(json.dumps(event), flush=True)


            def deliver(token):
                emit({{"work": {{"id": "7", "delivery": token, "attempt": 1, "enqueued": "2026-12-23T08:00:00Z", "headers": {{}}, "payload": os.getpid()}}}})


            def cancel(token, reason):
                emit({{"cancel": {{"id": "7", "delivery": token, "attempt": 1, "reason": reason}}}})


            signal.signal(signal.SIGALRM, expire)
            signal.alarm(10)
            sys.stdin.readline()
            """)
        executable.write_text(prelude + dedent(script), encoding="utf-8")
        executable.chmod(0o755)
        return Engine(directory=tmp_path, executable=executable)

    yield scripted
    assert not expired.exists(), "The worker left the engine running"


# --- [TESTS] ----------------------------------------------------------------------------


@pytest.mark.parametrize(
    ("ending", "outcome"),
    [
        pytest.param('emit("shutdown")', nullcontext(), id="acknowledged"),
        pytest.param('emit("shutdown"); sys.exit(75)', pytest.raises(RuntimeError, match="75"), id="failed-after-acknowledgement"),
        pytest.param("", pytest.raises(RuntimeError, match="acknowledging"), id="missing-acknowledgement"),
        pytest.param("sys.exit(75)", pytest.raises(RuntimeError, match="75"), id="failed"),
    ],
)
def test_engine_exit_decides_the_outcome_after_refused_writes(peer: Callable[[str], Engine], ending: str, outcome: AbstractContextManager[object]) -> None:
    """Close the input inside a completion larger than a pipe, before the worker requests shutdown."""
    engine = peer(f"""\
        deliver("a" * 2**20)
        assert os.read(0, 11) == b'{{"complete"'
        os.close(0)
        cancel("a", "late")
        {ending}
        """)
    shutdown = asyncio.Event()

    async def handler(_: Job) -> None:
        task = asyncio.current_task()
        assert task is not None
        task.add_done_callback(lambda _: shutdown.set())
        await asyncio.sleep(0)

    with outcome:
        asyncio.run(work(Receiver(), handler, engine=engine, shutdown=shutdown))


@pytest.mark.parametrize(
    ("requests", "reply"), [pytest.param(2, "", id="same-turn"), pytest.param(1, 'cancel("a", "drain")', id="during-drain"), pytest.param(1, 'emit("shutdown")', id="after-acknowledgement")]
)
def test_second_cancellation_stops_an_engine_that_ignores_shutdown(peer: Callable[[str], Engine], requests: int, reply: str) -> None:
    """Cancel on entry and again from cleanup, which starts once the peer answers the first request."""
    engine = peer(f"""\
        deliver("a")
        sys.stdin.readline()
        {reply}
        signal.pause()
        """)
    pids: list[object] = []

    async def handler(job: Job) -> None:
        pids.append(job.payload)
        for _ in range(requests):
            worker.cancel()
        try:
            await asyncio.sleep(10)
        finally:
            worker.cancel()

    with asyncio.Runner() as runner:
        worker = runner.get_loop().create_task(work(Receiver(), handler, engine=engine))
        with pytest.raises(asyncio.CancelledError) as cancelled:
            runner.get_loop().run_until_complete(worker)
        assert cancelled.value.__cause__ is None
        (pid,) = pids
        assert isinstance(pid, int)
        with pytest.raises(ChildProcessError):
            os.waitpid(pid, os.WNOHANG)


def test_repeated_cancellation_waits_for_cleanup_and_keeps_the_engine_failure(peer: Callable[[str], Engine]) -> None:
    """Hold cleanup until the engine has exited and the worker has nothing else to do."""
    engine = peer("""\
        deliver("a")
        sys.stdin.readline()
        cancel("a", "timeout")
        emit("shutdown")
        sys.exit(75)
        """)
    selector = IdleSelector()
    cleaned: list[str] = []

    def interrupt(pid: object) -> asyncio.Event:
        """Cancel the worker while its engine has exited but remains unreaped."""
        assert isinstance(pid, int)
        with suppress(ChildProcessError):
            os.waitid(os.P_PID, pid, os.WEXITED | os.WNOWAIT)
        worker.cancel()
        selector.idle = asyncio.Event()
        return selector.idle

    async def handler(job: Job) -> None:
        worker.cancel()
        try:
            await asyncio.Event().wait()
        finally:
            await interrupt(job.payload).wait()
            cleaned.append(job.delivery)

    with asyncio.Runner(loop_factory=lambda: asyncio.SelectorEventLoop(selector)) as runner:
        worker = runner.get_loop().create_task(work(Receiver(), handler, engine=engine))
        with pytest.raises(asyncio.CancelledError) as cancelled:
            runner.get_loop().run_until_complete(worker)
        assert cleaned == ["a"]
        failure = cancelled.value.__cause__
        assert isinstance(failure, RuntimeError)
        assert "75" in str(failure)


@pytest.mark.parametrize("factory", [pytest.param(None, id="scheduled"), pytest.param(asyncio.eager_task_factory, id="eager")])
def test_failed_and_cancelled_deliveries_retry_before_the_next_one_completes(
    peer: Callable[[str], Engine], tmp_path: Path, caplog: pytest.LogCaptureFixture, factory: Callable[..., asyncio.Task[None]] | None
) -> None:
    """Reuse the job ID across deliveries and cancel each superseded token beside the live one. Eager handlers can finish before their task is returned."""
    engine = peer("""\
        with open("received", "w", encoding="utf-8") as received:
            deliver("raises")
            received.write(sys.stdin.readline())
            deliver("propagates")
            cancel("raises", "stale")
            cancel("propagates", "timeout")
            received.write(sys.stdin.readline())
            deliver("suppresses")
            cancel("propagates", "stale")
            cancel("suppresses", "timeout")
            received.write(sys.stdin.readline())
            deliver("completes")
            received.write(sys.stdin.readline())
        emit("shutdown")
        """)
    failure = ConnectionRefusedError("ledger")
    cancellations: list[tuple[str, str]] = []

    async def handler(job: Job) -> None:
        match job.delivery:
            case "raises":
                raise failure
            case "completes":
                return
            case delivery:
                try:
                    await asyncio.Event().wait()
                except asyncio.CancelledError as cancelled:
                    cancellations.append((delivery, str(cancelled)))
                    if delivery == "propagates":
                        raise

    with asyncio.Runner() as runner:
        runner.get_loop().set_task_factory(factory)
        runner.run(work(Receiver(), handler, engine=engine))

    assert cancellations == [("propagates", "timeout"), ("suppresses", "timeout")]
    assert [record.exc_info and record.exc_info[1] for record in caplog.records if record.name == work.__module__] == [failure]
    retry = {"retry": {"delay": None}}
    assert [json.loads(line) for line in (tmp_path / "received").read_text(encoding="utf-8").splitlines()] == [
        {"complete": {"id": "7", "delivery": "raises", "outcome": retry}},
        {"complete": {"id": "7", "delivery": "propagates", "outcome": retry}},
        {"complete": {"id": "7", "delivery": "suppresses", "outcome": retry}},
        {"complete": {"id": "7", "delivery": "completes", "outcome": "completed"}},
    ]


@pytest.mark.parametrize(
    "event",
    [
        pytest.param("emit(None)", id="null"),
        pytest.param('deliver("b")', id="overlapping-deliveries"),
        pytest.param("sys.stdout.write('\"shutdown\"'); sys.stdout.flush()", id="unterminated-acknowledgement"),
    ],
)
def test_protocol_failure_settles_the_active_delivery_and_stops_the_engine(peer: Callable[[str], Engine], event: str) -> None:
    """Keep the peer running after a bad message so that the worker must end it."""
    engine = peer(f"""\
        deliver("a")
        {event}
        os.close(1)
        signal.pause()
        """)
    settled: list[object] = []

    async def handler(job: Job) -> None:
        try:
            await asyncio.sleep(10)
        except asyncio.CancelledError:
            settled.append(job.payload)
            raise

    with asyncio.Runner() as runner:
        with pytest.raises(RuntimeError, match="delivery message"):
            runner.run(work(Receiver(), handler, engine=engine))
        (pid,) = settled
        assert isinstance(pid, int)
        with pytest.raises(ChildProcessError):
            os.waitpid(pid, os.WNOHANG)
