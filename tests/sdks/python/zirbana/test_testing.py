"""Lease services from an engine that is played, in Python and C#, and end a test in every way it can end."""

import asyncio
from collections.abc import Callable, Mapping, Sequence
from concurrent.futures import ThreadPoolExecutor
from contextlib import AbstractContextManager
import json
from multiprocessing import get_context
from pathlib import Path
from typing import Any, Final
import warnings
import pytest
from zirbana import postgres, queue
from zirbana.engine import Engine, EngineError
from zirbana.testing import fixture, FixtureError

# --- [VALUES] ---------------------------------------------------------------------------

SCENARIOS: Final[Sequence[Mapping[str, Any]]] = json.loads((Path(__file__).parents[2] / "fixtures.json").read_text(encoding="utf-8"))
LEASED: Final[Mapping[str, Any]] = SCENARIOS[0]["turns"][0]["engine"][0]["result"]
DONE: Final[Mapping[str, Any]] = {"jsonrpc": "2.0", "id": 1, "result": None}
REQUEST: Final[Mapping[str, Any]] = {"resources": [{"key": "resource", "request": {"postgres": {}}}], "instance": "shared"}

# --- [OPERATIONS] -----------------------------------------------------------------------


def leased(**resources: object) -> dict[str, object]:
    """Answer with one database, or with the resources given."""
    values = LEASED["values"]
    return {"jsonrpc": "2.0", "id": 1, "result": {"handle": 19, "values": values | {"resources": resources} if resources else values}}


def requests(answers: list[list[Any]]) -> list[object]:
    """Return what was asked for, in its order."""
    return [line["params"] for turn in answers for line in turn]


def expected(row: Mapping[str, Any]) -> list[Any]:
    """Return the requests of a row in their order."""
    acquire = {"resources": [{"key": "resource", "request": {"postgres": {"extensions": ["pg_trgm"]}}}], "instance": "own"}
    return [acquire, *(line["params"] for turn in row["turns"] for line in turn["worker"])]


# --- [TESTS] ----------------------------------------------------------------------------

# --- [EXCHANGES]


@pytest.mark.parametrize("row", [pytest.param(row, id=row["name"]) for row in SCENARIOS])
def test_a_python_test_gives_back_what_it_leased(tmp_path: Path, script: Callable[..., Engine], answers: Callable[[Path], list[list[Any]]], row: Mapping[str, Any]) -> None:
    """Crash a server of the test's own and leave."""
    scope = fixture(postgres(extensions=["pg_trgm"]), engine=script(**row), instance="own")

    def lease() -> object:
        try:
            with scope as (database, controls):
                controls.crash()
        except FixtureError as error:
            return {"code": error.code, "data": error.data}
        except EngineError as error:
            return "ended" if error.status == row["status"] else error
        except LookupError, RuntimeError:
            return "unreadable"
        else:
            return {"database": database.database, "port": database.port, "variables": scope.variables}

    assert lease() == row["outcome"]
    assert requests(answers(tmp_path)) == expected(row)


@pytest.mark.parametrize("row", [pytest.param(row, id=row["name"]) for row in SCENARIOS])
def test_a_csharp_test_gives_back_what_it_leased(dotnet: Callable[..., Any], tmp_path: Path, script: Callable[..., Engine], answers: Callable[[Path], list[list[Any]]], row: Mapping[str, Any]) -> None:
    """Do the same through the fixtures of .NET."""
    script(**row)

    assert dotnet("fixture", tmp_path) == row["outcome"]
    assert requests(answers(tmp_path)) == expected(row)


# --- [CONCURRENCY]


def test_threads_and_tasks_lease_side_by_side(tmp_path: Path) -> None:
    """Lease from many threads and tasks at once, and one fixture within another."""
    program = tmp_path / "engine"
    program.write_text(f"#!/bin/sh\nread -r _; echo '{json.dumps(leased())}'; read -r _; echo '{json.dumps(DONE)}'", encoding="utf-8")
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
        assert {*threads.map(lease, range(50)), *asyncio.run(lease_together())} == {5432}


def test_csharp_tests_lease_side_by_side_and_a_cancelled_one_ends_its_engine(dotnet: Callable[..., Any], tmp_path: Path, script: Callable[..., Engine]) -> None:
    """Cancel one wait beside twenty leases. A constant of another app reads nothing from them."""
    script(turns=[{"engine": [leased()], "worker": [None]}, {"engine": [DONE], "worker": []}])

    assert dotnet("fixtures", tmp_path) == {"cancelled": 1, "foreign": 1, "leased": 20}


def test_a_cancelled_test_stops_waiting_and_ends_its_engine(tmp_path: Path, script: Callable[..., Engine], answers: Callable[[Path], list[list[Any]]]) -> None:
    """Give up a wait that the engine never answers."""
    engine = script(turns=[{"engine": [], "worker": [None]}], status=None)

    async def lease() -> None:
        with pytest.raises(TimeoutError):
            async with asyncio.timeout(0.5), fixture(postgres(), engine=engine):
                pass

    asyncio.run(lease())

    assert requests(answers(tmp_path)) == [REQUEST]


def test_a_forked_child_leaves_the_lease_to_its_parent_and_takes_its_own(tmp_path: Path, script: Callable[..., Engine], answers: Callable[[Path], list[list[Any]]]) -> None:
    """End a scope in a child that has none of its parent's threads, and lease there from an engine of its own."""
    engine = script(turns=[{"engine": [leased()], "worker": [None]}, {"engine": [DONE], "worker": []}])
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
        turns=[{"engine": [leased(db=LEASED["values"]["resources"]["resource"], receipts=messages)], "worker": [None]}, {"engine": [DONE], "worker": [None]}, {"engine": [DONE], "worker": []}]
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
