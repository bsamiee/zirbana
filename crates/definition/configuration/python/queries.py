from collections.abc import AsyncIterator, Callable, Coroutine, Iterator, Mapping, Sequence
from dataclasses import dataclass
from datetime import datetime
from typing import Any, LiteralString, overload
from psycopg import adapters, AsyncConnection, AsyncCursor, AsyncRawCursor, Connection, Cursor, RawCursor
from psycopg.rows import BaseRowFactory, kwargs_row, RowMaker
from psycopg.types.array import ArrayLoader

# --- [TYPES] ----------------------------------------------------------------------------

type Array[Item] = list[Item] | list[Array[Item]]

type Document = str | float | bool | Sequence[object] | Mapping[str, object]

type Statement = tuple[LiteralString, list[object]]


@dataclass(frozen=True, slots=True)
class Query[**Parameters, Row]:
    """SQL of one file. A call runs it on a connection, in the transaction that is open there.

    Other raw cursors of Psycopg run it too, such as `RawServerCursor`: give them `rows` as `row_factory`, and `*statement(...)` to `execute`.
    """

    statement: Callable[Parameters, Statement]
    rows: BaseRowFactory[Row]

    @overload
    def __call__(self, connection: Connection[Any], /, *parameters: Parameters.args, **named: Parameters.kwargs) -> Cursor[Row]: ...
    @overload
    def __call__(self, connection: AsyncConnection[Any], /, *parameters: Parameters.args, **named: Parameters.kwargs) -> Coroutine[Any, Any, AsyncCursor[Row]]: ...
    def __call__(self, connection: Connection[Any] | AsyncConnection[Any], /, *parameters: Parameters.args, **named: Parameters.kwargs) -> object:
        return self._cursor(connection).execute(*self.statement(*parameters, **named))

    @overload
    def stream(self, connection: Connection[Any], /, *parameters: Parameters.args, **named: Parameters.kwargs) -> Iterator[Row]: ...
    @overload
    def stream(self, connection: AsyncConnection[Any], /, *parameters: Parameters.args, **named: Parameters.kwargs) -> AsyncIterator[Row]: ...
    def stream(self, connection: Connection[Any] | AsyncConnection[Any], /, *parameters: Parameters.args, **named: Parameters.kwargs) -> object:
        """Read rows as they arrive, for a result too large to hold."""
        return self._cursor(connection).stream(*self.statement(*parameters, **named))

    def _cursor(self, connection: Connection[Any] | AsyncConnection[Any], /) -> RawCursor[Row] | AsyncRawCursor[Row]:
        return RawCursor(connection, row_factory=self.rows) if isinstance(connection, Connection) else AsyncRawCursor(connection, row_factory=self.rows)


# --- [OPERATIONS] -----------------------------------------------------------------------


def query[**Parameters, Row](row: Callable[..., Row], arrays: Mapping[str, str] | None = None, /) -> Callable[[Callable[Parameters, Statement]], Query[Parameters, Row]]:
    """Read each row as `row`.

    Psycopg returns an array as text when the connection does not know its type. `arrays` names such columns, each with the type its items are read as.

    Returns:
        Decorator of the function that gives the statement and its parameters.
    """
    loaders = {column: type("ItemLoader", (ArrayLoader,), {"base_oid": adapters.types[item].oid}) for column, item in (arrays or {}).items()}

    def rows(cursor: Any, /) -> RowMaker[Row]:
        load = {column: loader(0, cursor).load for column, loader in loaders.items()}

        def read(**values: Any) -> Row:
            return row(**values | {column: read_items(values[column].encode()) for column, read_items in load.items() if isinstance(values[column], str)})

        return kwargs_row(read if load else row)(cursor)

    return lambda statement: Query(statement, rows)


def exact(kind: Callable[[Any], object], value: Any, /) -> object:
    """Send a value as the type PostgreSQL described. Psycopg chooses one by the value alone, such as `smallint` for 5."""
    return None if value is None else kind(value)


def unzoned(value: datetime, /) -> datetime:
    """Refuse a time zone for `timestamp`. PostgreSQL would move the value to the zone of the session."""
    if value.tzinfo is not None:
        raise ValueError(f"`timestamp` holds no time zone, and {value} has one")
    return value


def each(kind: Callable[[Any], object], values: Any, /) -> object:
    """Send the items of an array as the type PostgreSQL described."""
    return None if values is None else [each(kind, item) if isinstance(item, list) else exact(kind, item) for item in values]


def documents(kind: Callable[[Any], object], values: Any, /) -> object:
    """Send each item of a list as one JSON document, also an item that is a list."""
    return None if values is None else [exact(kind, item) for item in values]
