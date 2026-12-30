"""Lease services from an engine that is played, in Python and C#, and end a test in every way it can end."""

import asyncio
from collections.abc import Callable, Mapping, Sequence
from concurrent.futures import ThreadPoolExecutor
from contextlib import AbstractContextManager, suppress
from itertools import starmap
import json
from multiprocessing import get_context
import os
from pathlib import Path
import signal
from subprocess import CalledProcessError
from typing import Any, Final
import warnings
import pytest
from zirbana import postgres, queue
from zirbana.engine import Engine
from zirbana.testing import fixture, FixtureError

# --- [VALUES] ---------------------------------------------------------------------------

SCENARIOS: Final[Sequence[Mapping[str, Any]]] = json.loads((Path(__file__).parents[2] / "fixtures.json").read_text(encoding="utf-8"))
LEASED: Final[Mapping[str, Any]] = SCENARIOS[0]["turns"][0]["engine"][0]["result"]
REQUEST: Final[Mapping[str, Any]] = {"resources": [{"key": "resource", "request": {"postgres": {}}}], "instance": "shared"}

# --- [OPERATIONS] -----------------------------------------------------------------------


def leased(request: int, handle: int = 19, **resources: object) -> dict[str, object]:
    """Answer with one database, or with the resources given."""
    values = LEASED["values"]
    return {"jsonrpc": "2.0", "id": request, "result": {"handle": handle, "values": values | {"resources": resources} if resources else values}}


def done(request: int) -> dict[str, object]:
    """Answer an operation or a release."""
    return {"jsonrpc": "2.0", "id": request, "result": None}


def requests(answers: list[list[Any]]) -> list[object]:
    """Return what was asked for, in its order."""
    return [line["params"] for turn in answers for line in turn]


def expected(row: Mapping[str, Any]) -> list[Any]:
    """Return the requests of a row in their order. An engine that ends is asked again as a new one."""
    asked = [line["params"] for turn in row["turns"] for line in turn["worker"]]
    acquire = {"resources": [{"key": "resource", "request": {"postgres": {"extensions": ["pg_trgm"]}}}], "instance": "own"}
    return [acquire, *asked] if asked else [acquire, acquire]


# --- [TESTS] ----------------------------------------------------------------------------

# --- [EXCHANGES]


@pytest.mark.parametrize("row", [pytest.param(row, id=row["name"]) for row in SCENARIOS])
def test_a_python_test_gives_back_what_it_leased(tmp_path: Path, script: Callable[..., Engine], answers: Callable[[Path], list[list[Any]]], row: Mapping[str, Any]) -> None:
    """Crash a server of the test's own and leave, then lease another from the same engine."""

    def lease(*, crashes: bool) -> object:
        scope = fixture(postgres(extensions=["pg_trgm"]), engine=engine, instance="own")
        try:
            with scope as (database, controls):
                if crashes:
                    controls.crash()
        except FixtureError as error:
            return {"code": error.code, "data": error.data}
        except LookupError:
            return "unreadable"
        except CalledProcessError as error:
            return "ended" if error.returncode == row["status"] else error
        else:
            return {"database": database.database, "port": database.port, "variables": scope.variables}

    engine = script(**row)
    outcomes = [lease(crashes=True), lease(crashes=False)]

    assert outcomes == row["outcomes"]
    assert requests(answers(tmp_path)) == expected(row)


@pytest.mark.parametrize("row", [pytest.param(row, id=row["name"]) for row in SCENARIOS])
def test_a_csharp_test_gives_back_what_it_leased(dotnet: Callable[..., Any], tmp_path: Path, script: Callable[..., Engine], answers: Callable[[Path], list[list[Any]]], row: Mapping[str, Any]) -> None:
    """Do the same through the fixtures of .NET."""
    script(**row)

    assert dotnet("fixture", tmp_path) == row["outcomes"]
    assert requests(answers(tmp_path)) == expected(row)


# --- [CONCURRENCY]


def test_threads_and_tasks_share_one_engine_and_replace_one_that_died(tmp_path: Path) -> None:
    """Lease from many threads and tasks at once, and again after the engine was killed."""
    answer = json.dumps(leased(0)).replace('"id": 0', r'"id": \1')
    program, started = tmp_path / "engine", tmp_path / "started"
    program.write_text(f"""#!/bin/sh\necho $$ >>started\nexec sed -u 's|.*"id": \\([0-9]*\\).*|{answer}|'""", encoding="utf-8")
    program.chmod(0o755)
    engine = Engine(directory=tmp_path, executable=program)

    def lease(_: int) -> int:
        with fixture(postgres(), engine=engine) as database, fixture(postgres(), engine=engine):
            return database.port

    async def lease_together() -> list[int]:
        async def lease_async() -> int:
            async with fixture(postgres(), engine=engine) as database:
                return database.port

        return await asyncio.gather(*(lease_async() for _ in range(50)))

    with ThreadPoolExecutor(20) as threads:
        ports = [*threads.map(lease, range(50)), *asyncio.run(lease_together())]
    (pid,) = map(int, started.read_text(encoding="utf-8").split())
    os.kill(pid, signal.SIGKILL)
    with suppress(CalledProcessError):
        lease(0)
    lease(0)

    assert (set(ports), len(started.read_text(encoding="utf-8").split())) == ({5432}, 2)


def test_many_csharp_tests_share_one_engine_and_a_cancelled_one_gives_back_what_comes_late(
    dotnet: Callable[..., Any], tmp_path: Path, script: Callable[..., Engine], answers: Callable[[Path], list[list[Any]]]
) -> None:
    """Cancel one wait and lease twenty times from equal engines, before the engine answers any of them. A constant of another app reads nothing from them."""
    waits = 21
    handles = range(100, 100 + waits)
    script(
        turns=[
            {"engine": [], "worker": [None] * (waits - 1)},
            {"engine": list(starmap(leased, enumerate(handles, 1))), "worker": [None] * waits},
            {"engine": [done(request) for request in range(waits + 1, 2 * waits + 1)], "worker": []},
        ]
    )

    assert dotnet("fixtures", tmp_path) == {"cancelled": 1, "foreign": 1, "leased": waits - 1}
    first, others, releases = answers(tmp_path)
    assert (len(first), len(others)) == (1, waits - 1)
    assert sorted(line["params"]["handle"] for line in releases) == [*handles]


def test_a_cancelled_test_stops_waiting_and_gives_back_what_comes_late(tmp_path: Path, script: Callable[..., Engine], answers: Callable[[Path], list[list[Any]]]) -> None:
    """Give up a wait, and lease again before the engine answers either request."""
    engine = script(turns=[{"engine": [], "worker": [None]}, {"engine": [leased(1), leased(2, 20)], "worker": [None, None]}, {"engine": [done(3), done(4)], "worker": []}])

    async def lease() -> None:
        with pytest.raises(TimeoutError):
            async with asyncio.timeout(0), fixture(postgres(), engine=engine):
                pass
        async with fixture(postgres(), engine=engine):
            pass

    asyncio.run(lease())

    assert requests(answers(tmp_path)) == [REQUEST, REQUEST, {"handle": 19}, {"handle": 20}]


def test_a_forked_child_leaves_the_lease_to_its_parent_and_takes_its_own(tmp_path: Path, script: Callable[..., Engine], answers: Callable[[Path], list[list[Any]]]) -> None:
    """End a scope in a child that has none of its parent's threads, and lease there from an engine of its own."""
    engine = script(turns=[{"engine": [leased(1)], "worker": [None]}, {"engine": [done(2)], "worker": []}])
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
        child.join(20)
        child.kill()

    assert (child.exitcode, requests(answers(tmp_path))) == (0, [REQUEST, REQUEST, {"handle": 19}, {"handle": 19}])


# --- [SOURCES]


def test_a_class_of_resources_becomes_an_instance_with_their_connections(tmp_path: Path, script: Callable[..., Engine], answers: Callable[[Path], list[list[Any]]]) -> None:
    """Lease a queue in the database beside it on servers of their own, and take one of them down by its connection."""

    class Shop:
        db = postgres()
        receipts = queue(database=db, message={"type": "object"})

    messages = {"STORE": "postgres", "URL": "hush", "POOL_URL": "hush", "NAME": "receipts", "TLS": "false"}
    engine = script(
        turns=[{"engine": [leased(1, db=LEASED["values"]["resources"]["resource"], receipts=messages)], "worker": [None]}, {"engine": [done(2)], "worker": [None]}, {"engine": [done(3)], "worker": []}]
    )
    with pytest.raises(ValueError, check=lambda error: type(error) is ValueError), fixture(Shop.receipts, engine=engine):
        pass
    with fixture(Shop, engine=engine, instance="own") as (shop, controls):
        assert (shop.db.database, shop.receipts.name, shop.receipts.message) == ("studio", "receipts", {"type": "object"})
        controls.crash(shop.db)
        with pytest.raises(LookupError):
            controls.stop()

    entries = [{"key": "db", "request": {"postgres": {}}}, {"key": "receipts", "request": {"queue": {"database": "db", "message": {"type": "object"}}}}]
    assert requests(answers(tmp_path)) == [{"resources": entries, "instance": "own"}, {"handle": 19, "action": {"resource": "db", "operation": "crash"}}, {"handle": 19}]
