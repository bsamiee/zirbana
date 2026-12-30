"""Read after a write from the server that the table of all SDKs names, over blocking and asynchronous connections."""

import asyncio
from collections.abc import Callable, Mapping, Sequence
from contextlib import nullcontext
from datetime import timedelta
from functools import partial
import json
from pathlib import Path
from string.templatelib import Template
from typing import Any, Final
from psycopg import AsyncConnection, Connection, DatabaseError, OperationalError
from psycopg.pq import TransactionStatus
import pytest
from zirbana.connections import Port, RelationalDatabase, Secret
from zirbana.replication import current_position, read_after

# --- [VALUES] ---------------------------------------------------------------------------

TABLE: Final[Mapping[str, Any]] = json.loads((Path(__file__).parents[2] / "replication.json").read_text(encoding="utf-8"))
URLS: Final[Mapping[str, Any]] = TABLE["database"]
KINDS: Final[Sequence[type[Connection[Any] | AsyncConnection[Any]]]] = (Connection, AsyncConnection)

# --- [FIXTURES] -------------------------------------------------------------------------


def database(row: Mapping[str, Any]) -> RelationalDatabase:
    """Return the database of a row, whose two URLs are one where it is alone."""
    pool, read = Secret(URLS["pool_url"]), Secret(URLS["pool_url" if row.get("is_alone") else "read_url"])
    return RelationalDatabase(host="pool", port=Port(5432), user="media", password=Secret("media"), database="media", url=pool, pool_url=pool, read_url=read, tls=False, authority=None)


@pytest.fixture
def serve(connection: Callable[..., Any]) -> Callable[..., tuple[Callable[[str], Any], dict[str, Any]]]:
    """Stand in for the servers of a row. Return what opens a connection to a URL, and each one it opened."""

    def answer(row: Mapping[str, Any], statement: Template) -> object:
        text, values = "".join(statement.strings), [value.value for value in statement.interpolations]
        standby = row["standby"]
        if "WAIT FOR LSN" not in text:
            assert ("wal_positions.is_reached" in text, values) == (True, [TABLE["position"]])
            return standby["is_reached"]
        assert values[0] == TABLE["lsn"]
        if "fails" in standby:
            refusal = DatabaseError("syntax error")
            refusal.sqlstate = standby["fails"]
            raise refusal
        return standby["wait"]

    def start(kind: type[Connection[Any] | AsyncConnection[Any]], row: Mapping[str, Any]) -> tuple[Callable[[str], Any], dict[str, Any]]:
        opened = dict[str, Any]()

        def connect(url: str) -> nullcontext[Any]:
            if url == URLS["read_url"] and row["standby"] is None:
                raise OperationalError("connection refused")
            opened[url] = connection(kind, nullcontext(), partial(answer, row))
            return nullcontext(opened[url])

        async def connect_async(url: str) -> nullcontext[Any]:
            await asyncio.sleep(0)
            return connect(url)

        return connect if kind is Connection else connect_async, opened

    return start


def read[Value](kind: type[Connection[Any] | AsyncConnection[Any]], connect: Callable[[str], Any], row: Mapping[str, Any], use: Callable[[Any], Value]) -> Value:
    """Use the connection that a read gets."""
    reading: Any = read_after(connect, database(row), row["after"], timeout=timedelta(seconds=1))

    async def read_async() -> Value:
        async with reading as reader:
            return use(reader)

    if kind is AsyncConnection:
        return asyncio.run(read_async())
    with reading as reader:
        return use(reader)


# --- [TESTS] ----------------------------------------------------------------------------

# --- [POSITIONS]


@pytest.mark.parametrize("kind", KINDS)
@pytest.mark.parametrize("row", [pytest.param(row, id=row["name"]) for row in TABLE["positions"]])
def test_a_position_comes_from_a_writer_that_has_a_standby(connection: Callable[..., Any], kind: type[Connection[Any] | AsyncConnection[Any]], row: Mapping[str, Any]) -> None:
    """Take the position after a commit, and ask nothing of a database that is alone."""
    asked = list[str]()

    def answer(statement: Template) -> str:
        asked.extend(statement.strings)
        return str(TABLE["position"])

    position: Any = current_position(connection(kind, nullcontext(), answer), database(row))

    assert (position if isinstance(position, str) else asyncio.run(position)) == row["position"]
    assert bool(asked) == ("is_alone" not in row)


def test_a_position_before_the_commit_is_refused(connection: Callable[..., Any]) -> None:
    """Ask inside the transaction, whose commit would come after the position."""
    writer = connection(Connection, nullcontext(), str)
    writer.info.transaction_status = TransactionStatus.INTRANS

    with pytest.raises(RuntimeError):
        current_position(writer, database({}))


# --- [READS]


@pytest.mark.parametrize("kind", KINDS)
@pytest.mark.parametrize("row", [pytest.param(row, id=row["name"]) for row in TABLE["reads"]])
def test_a_read_goes_to_a_server_that_has_the_write(serve: Callable[..., Any], kind: type[Connection[Any] | AsyncConnection[Any]], row: Mapping[str, Any]) -> None:
    """Give the read the connection to the URL of the row."""
    connect, opened = serve(kind, row)

    reader = read(kind, connect, row, lambda reader: reader)

    assert reader is opened[URLS[row["on"]]]
    assert "standby" in row or URLS["read_url"] not in opened


@pytest.mark.parametrize("kind", KINDS)
def test_a_read_that_fails_on_a_standby_is_not_repeated_on_the_writer(serve: Callable[..., Any], kind: type[Connection[Any] | AsyncConnection[Any]]) -> None:
    """Raise the error of the driver from the read itself."""
    row = TABLE["reads"][0]
    connect, opened = serve(kind, row)

    def fail(_: object) -> None:
        raise OperationalError("canceling statement due to conflict with recovery")

    with pytest.raises(OperationalError, match="conflict"):
        read(kind, connect, row, fail)
    assert [*opened] == [URLS["read_url"]]


# --- [CSHARP]


def test_a_csharp_read_goes_to_a_server_that_has_the_write(dotnet: Callable[..., Any]) -> None:
    """Play every row over real connections to two stand-ins for PostgreSQL, and leave a standby alone that no row mentions."""
    seen = dotnet("replication", Path(__file__).parents[2] / "replication.json")

    assert seen == {name: [row[field] for row in TABLE[name]] for name, field in (("positions", "position"), ("reads", "on"))}
