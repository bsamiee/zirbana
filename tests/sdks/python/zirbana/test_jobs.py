"""Hold the queue worker to the exchanges that every language shares, and to its own cancellation."""

import asyncio
from collections.abc import Awaitable, Callable, Mapping
from contextlib import nullcontext, suppress
from dataclasses import dataclass
from datetime import timedelta
import json
import os
from pathlib import Path
from typing import Any, Final, Literal
import pytest
from zirbana.engine import Engine
from zirbana.jobs import Job, work

# --- [FIXTURES] -------------------------------------------------------------------------

SDKS: Final = Path(__file__).parents[2]
CONTRACT: Final[Mapping[str, Any]] = json.loads((SDKS / "jobs.json").read_text(encoding="utf-8"))


@dataclass(frozen=True, slots=True, kw_only=True)
class Receiver:
    """A PostgreSQL queue with receiver access."""

    name: str
    url: str
    pool_url: str
    store: str = "postgres"
    role: Literal["receiver"] = "receiver"


async def working(folder: Path, exchange: Mapping[str, object], handler: Callable[[Job], Awaitable[None]], shutdown: asyncio.Event | None = None) -> None:
    """Run the worker as the contract's opening states, against an engine that plays the exchange."""
    (folder / "exchange.json").write_text(json.dumps(exchange), encoding="utf-8")
    opening = CONTRACT["opening"]
    settings = opening["worker"]

    def span(text: str) -> timedelta:
        return timedelta(microseconds=int(text.removesuffix("us")))

    await work(
        Receiver(**opening["source"]),
        handler,
        engine=Engine(directory=folder, executable=SDKS / "engine.js"),
        shutdown=shutdown,
        slots=opening["slots"],
        handler_timeout=span(settings["timeout"]),
        retry={**settings["retry"], "initial": span(settings["retry"]["initial"]), "cap": span(settings["retry"]["cap"])},
        version=settings["version"],
    )


def await_exit() -> None:
    """Block the loop until the engine has exited, and leave it unreaped."""
    with suppress(ChildProcessError):
        os.waitid(os.P_ALL, 0, os.WEXITED | os.WNOWAIT)


async def clean_up() -> None:
    """Take more turns of the loop than a worker needs to return without its handler."""
    for _ in range(100):
        await asyncio.sleep(0)


# --- [TESTS] ----------------------------------------------------------------------------


@pytest.mark.parametrize("factory", [pytest.param(None, id="scheduled"), pytest.param(asyncio.eager_task_factory, id="eager")])
@pytest.mark.parametrize("row", [pytest.param(row, id=row["name"]) for row in (*CONTRACT["served"], *CONTRACT["faulted"])])
def test_the_worker_keeps_the_contract(tmp_path: Path, caplog: pytest.LogCaptureFixture, row: Mapping[str, Any], factory: Callable[..., asyncio.Task[None]] | None) -> None:
    """Follow the words of each payload, one list for each attempt."""
    shutdown = asyncio.Event()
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
        if not {"hold", "absorb", "linger"}.isdisjoint(words):
            try:
                await asyncio.Event().wait()
            except asyncio.CancelledError as cancelled:
                if "linger" in words:
                    await_exit()
                    await clean_up()
                reasons.append(str(cancelled))
                if "absorb" not in words:
                    raise

    with asyncio.Runner() as runner, pytest.raises(RuntimeError, match=row["fails"]) if "fails" in row else nullcontext():
        runner.get_loop().set_task_factory(factory)
        runner.run(working(tmp_path, row, handler, shutdown))

    assert reasons == row.get("reasons", [])
    assert [record.exc_info and record.exc_info[1] for record in caplog.records if record.name == work.__module__] == raised
    with pytest.raises(ChildProcessError):
        os.waitpid(-1, os.WNOHANG)


@pytest.mark.parametrize(
    ("requests", "reply", "status"),
    [
        pytest.param(2, [], None, id="same-turn"),
        pytest.param(1, [{"cancel": {"of": "a1", "reason": "shutdown"}}], None, id="during-drain"),
        pytest.param(1, ["shutdown"], None, id="after-acknowledgement"),
        pytest.param(1, [{"cancel": {"of": "a1", "reason": "timeout"}}, "shutdown"], 75, id="after-exit"),
    ],
)
def test_a_second_cancellation_stops_the_engine_waits_for_cleanup_and_keeps_an_earlier_failure(tmp_path: Path, requests: int, reply: list[object], status: int | None) -> None:
    """Cancel on entry and again from cleanup, which starts once the engine answers the first request."""
    exchange = {"turns": [{"engine": [{"work": {"of": "a1"}}], "worker": ["shutdown"]}, {"engine": reply}], "status": status}
    cleaned: list[str] = []

    async def handler(job: Job) -> None:
        for _ in range(requests):
            worker.cancel()
        try:
            await asyncio.Event().wait()
        finally:
            if status is not None:
                await_exit()
            worker.cancel()
            await clean_up()
            cleaned.append(job.delivery)

    with asyncio.Runner() as runner:
        worker = runner.get_loop().create_task(working(tmp_path, exchange, handler))
        with pytest.raises(asyncio.CancelledError) as cancelled:
            runner.get_loop().run_until_complete(worker)
    assert cleaned == ["a1"]
    assert ("None" if status is None else f"status {status}") in str(cancelled.value.__cause__)
    with pytest.raises(ChildProcessError):
        os.waitpid(-1, os.WNOHANG)
