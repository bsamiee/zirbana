"""Work over a connection of Psycopg, described once for blocking and for asynchronous ones."""

from collections.abc import AsyncGenerator, Awaitable, Generator
from contextlib import AbstractAsyncContextManager, AbstractContextManager, AsyncExitStack
from string.templatelib import Template
from types import TracebackType
from typing import Any, cast, LiteralString, override
lazy from psycopg import AsyncConnection, AsyncCursor, Connection, Cursor
lazy from psycopg.pq import TransactionStatus
lazy from psycopg.rows import scalar_row

# --- [TYPES] ----------------------------------------------------------------------------

type Database = Connection[Any] | AsyncConnection[Any]
type Opened = AbstractContextManager[object, bool | None] | AbstractAsyncContextManager[object, bool | None] | Awaitable[AbstractAsyncContextManager[object, bool | None]]


class Entered[Value](AbstractContextManager[Value, bool | None], AbstractAsyncContextManager[Value, bool | None]):
    """Scope that `with` enters over blocking connections and `async with` over asynchronous ones."""

    def __init__(self, scope: AbstractAsyncContextManager[Value, bool | None], /) -> None:
        """Take the description of the scope."""
        self._scope = scope

    @override
    def __enter__(self) -> Value:
        """Enter over a blocking connection."""
        return finished(self._scope.__aenter__())

    @override
    def __exit__(self, kind: type[BaseException] | None, error: BaseException | None, trace: TracebackType | None, /) -> bool | None:
        """Leave over a blocking connection."""
        return finished(self._scope.__aexit__(kind, error, trace))

    @override
    async def __aenter__(self) -> Value:
        """Enter over an asynchronous connection."""
        return await self._scope.__aenter__()

    @override
    async def __aexit__(self, kind: type[BaseException] | None, error: BaseException | None, trace: TracebackType | None, /) -> bool | None:
        """Leave over an asynchronous connection."""
        return await self._scope.__aexit__(kind, error, trace)


# --- [OPERATIONS] -----------------------------------------------------------------------

# --- [BLOCKING]


def finished[Value](work: Awaitable[Value], /) -> Value:
    """Return the value of work over a blocking connection, whose calls return before anything can wait for them.

    Raises:
        TypeError: If the work has to wait, as over an asynchronous connection.
    """
    steps = work.__await__()
    try:
        next(steps)
    except StopIteration as ended:
        return cast("Value", ended.value)
    steps.close()
    raise TypeError("An asynchronous connection needs `await`, `async with` or `async for`")


def iterated[Item](items: AsyncGenerator[Item], /) -> Generator[Item]:
    """Yield the items of a generator over a blocking connection."""
    try:
        while True:
            yield finished(anext(items))
    except StopAsyncIteration:
        return
    finally:
        finished(items.aclose())


# --- [CONNECTIONS]


def answered(connection: Database, work: Awaitable[object], /) -> object:
    """Return what work over a blocking connection gives, and hand the other kind to the caller to await."""
    return finished(work) if isinstance(connection, Connection) else work


async def enter(scopes: AsyncExitStack[bool | None], opened: Opened, /) -> object:
    """Enter what a driver opens, and leave it with the others."""
    match opened:
        case AbstractContextManager():
            return scopes.enter_context(opened)
        case AbstractAsyncContextManager():
            return await scopes.enter_async_context(opened)
        case _:
            return await scopes.enter_async_context(await opened)


async def execute(connection: Database, statement: LiteralString | Template, /) -> None:
    """Run a statement that answers with no rows."""
    match connection:
        case AsyncConnection():
            await connection.execute(statement)
        case Connection():
            connection.execute(statement)


async def scalar(connection: Database, statement: Template, /, *, prepare: bool | None = None) -> object:
    """Return the only value a statement answers with, whatever cursors and rows the app has chosen for its connection."""
    match connection:
        case AsyncConnection():
            return await anext(await AsyncCursor(connection, row_factory=scalar_row).execute(statement, prepare=prepare))
        case Connection():
            return next(Cursor(connection, row_factory=scalar_row).execute(statement, prepare=prepare))


def settled(connection: Database, statement: Template | None, refusal: str, /) -> object:
    """Return the text a statement answers with in a transaction of its own, awaited on an asynchronous connection. Without a statement the text is empty.

    Raises:
        RuntimeError: If the connection is in a transaction, which would hold what the statement does until its end.
    """
    if connection.info.transaction_status in {TransactionStatus.INTRANS, TransactionStatus.INERROR}:
        raise RuntimeError(refusal)
    return answered(connection, _settle(connection, statement))


async def _settle(connection: Database, statement: Template | None, /) -> str:
    if statement is None:
        return ""
    async with AsyncExitStack[bool | None]() as scopes:
        await enter(scopes, connection.transaction())
        return str(await scalar(connection, statement))


# --- [EXPORTS] --------------------------------------------------------------------------

__all__ = ()
