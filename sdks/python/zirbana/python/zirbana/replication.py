"""Read from a standby what the app has just written, or from the writer while the standby is behind."""

from collections.abc import AsyncGenerator, Awaitable, Callable, Coroutine
from contextlib import AbstractAsyncContextManager, AbstractContextManager, asynccontextmanager, AsyncExitStack, suppress
from dataclasses import dataclass
from datetime import timedelta
from re import fullmatch
from typing import Any, overload
lazy from psycopg import AsyncConnection, Connection, Error
from zirbana._psycopg import Database, enter, Entered, execute, Opened, scalar, settled
from zirbana.connections import RelationalDatabase

# --- [TYPES] ----------------------------------------------------------------------------

type _Connect = Callable[[str], Opened]


@dataclass(frozen=True, slots=True)
class _Write:
    """Write that a standby has to replay first, and how long it may take."""

    position: str
    lsn: str
    milliseconds: int


# --- [OPERATIONS] -----------------------------------------------------------------------

# --- [POSITIONS]


@overload
def current_position(connection: Connection[Any], database: RelationalDatabase, /) -> str: ...
@overload
def current_position(connection: AsyncConnection[Any], database: RelationalDatabase, /) -> Coroutine[Any, Any, str]: ...
def current_position(connection: Database, database: RelationalDatabase, /) -> object:
    """Return the position of the writer after a commit, as text that fits a cookie, a header and a job.

    Ask on any connection to `pool_url` once the transaction has committed. The text is empty where the database has no standby.

    A connection that is still in a transaction is refused, as its commit would come after the position.
    """
    has_standby = database.read_url != database.pool_url
    return settled(connection, t"SELECT wal_positions.current()" if has_standby else None, "Commit the transaction before you ask for its position")


# --- [READS]


@overload
def read_after[Reader: Connection[Any]](
    connect: Callable[[str], AbstractContextManager[Reader, bool | None]], database: RelationalDatabase, position: str | None, /, *, timeout: timedelta
) -> AbstractContextManager[Reader, bool | None]: ...
@overload
def read_after[Reader: AsyncConnection[Any]](
    connect: Callable[[str], AbstractAsyncContextManager[Reader, bool | None] | Awaitable[AbstractAsyncContextManager[Reader, bool | None]]],
    database: RelationalDatabase,
    position: str | None,
    /,
    *,
    timeout: timedelta,
) -> AbstractAsyncContextManager[Reader, bool | None]: ...
def read_after(connect: _Connect, database: RelationalDatabase, position: str | None, /, *, timeout: timedelta) -> object:
    """Open a transaction for reading that sees the write at a position. The scope begins on the server that has it and never runs twice.

    Args:
        connect: Opens a connection to a URL, as `Connection.connect`, `AsyncConnection.connect` or the pool of the app for that URL do.
        database: Database that the write went to.
        position: What `current_position` returned after the write. `None` reads from a standby at once, and text that is no position from the writer.
        timeout: How long a standby may take to replay the write before the writer is asked.

    Returns:
        Scope that gives the connection. Both servers refuse a write in it, and all of its statements see one state.
    """
    parts = fullmatch(r"[0-9]+-[0-9]+-([0-9A-F]{1,8}/[0-9A-F]{1,8})", position or "")
    write = None if parts is None else _Write(parts[0], parts[1], min(max(timeout // timedelta(milliseconds=1), 1), 2**31 - 1))
    has_standby = database.read_url != database.pool_url and (position is None or write is not None)
    return Entered(_reading(connect, database.pool_url, database.read_url if has_standby else None, write))


@asynccontextmanager
async def _reading(connect: _Connect, writer: str, standby: str | None, write: _Write | None, /) -> AsyncGenerator[Database]:
    async with AsyncExitStack[bool | None]() as scopes:
        replayed = None if standby is None else await _replayed(scopes, connect, standby, write)
        yield await _begin(scopes, connect, writer) if replayed is None else replayed


async def _replayed(scopes: AsyncExitStack[bool | None], connect: _Connect, url: str, write: _Write | None, /) -> Database | None:
    """Begin on the standby, unless it is away, late or on another timeline. A late one is not asked again, as its transaction may not see what it replays now."""
    with suppress(Error):
        async with AsyncExitStack[bool | None]() as trial:
            connection = await _begin(trial, connect, url)
            if write is None or (
                await scalar(connection, t"WAIT FOR LSN {write.lsn:l} WITH (TIMEOUT {write.milliseconds:l}, NO_THROW)", prepare=False) != "timeout"
                and await scalar(connection, t"SELECT wal_positions.is_reached({write.position})") is True
            ):
                scopes.push_async_exit(trial.pop_all())
                return connection
    return None


async def _begin(scopes: AsyncExitStack[bool | None], connect: _Connect, url: str, /) -> Database:
    connection = await enter(scopes, connect(url))
    if not isinstance(connection, (AsyncConnection, Connection)):
        raise TypeError(f"{connection!r} is no connection of Psycopg")
    await enter(scopes, connection.transaction())
    await execute(connection, "SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY")
    return connection


# --- [EXPORTS] --------------------------------------------------------------------------

__all__ = ["current_position", "read_after"]
