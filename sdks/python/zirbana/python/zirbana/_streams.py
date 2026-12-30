"""Read the records of a stream live, without a consumer group."""

import asyncio
from collections.abc import AsyncGenerator, AsyncIterable, Coroutine, Generator, Iterable, Mapping, Sequence
from contextlib import ExitStack, nullcontext, suppress
from dataclasses import dataclass, field
from datetime import datetime, timedelta
import json
from string.templatelib import Template
import threading
from time import monotonic
from typing import Any, cast, Final, Literal, Never, overload, override, Protocol
lazy from psycopg import AsyncConnection, Connection, Error
from zirbana._psycopg import Database, execute, finished, iterated, scalar, settled
from zirbana._termination import blocking_termination, termination
from zirbana.connections import Stream

# --- [VALUES] ---------------------------------------------------------------------------

_CONNECTION: Final[Mapping[str, Any]] = frozendict(autocommit=True, tcp_user_timeout=30_000)
_SESSIONS: Final[dict[_Key, _SharedSession]] = {}

# --- [TYPES] ----------------------------------------------------------------------------

type _Blocking = Connection[Any]
type _Key = tuple[asyncio.AbstractEventLoop, str, str]
type _Position = int | Literal["start", "end"]
type _Question = str | tuple[bool, int | None]
type StreamItem[Message] = StreamRecord[Message] | Gap | Keepalive

# --- [ITEMS]


@dataclass(frozen=True, slots=True, kw_only=True)
class StreamRecord[Message = object]:
    """Record of a stream."""

    cursor: str
    position: int
    id: str
    key: str | None
    sent: datetime
    headers: Mapping[str, str] = field(repr=False)
    payload: Message = field(repr=False)


@dataclass(frozen=True, slots=True, kw_only=True)
class Gap:
    """Records that the reader has not seen and that are gone, as they were older than the stream retains. Nobody knows how many if the stream was made again."""

    cursor: str
    lost: int | None


@dataclass(frozen=True, slots=True, kw_only=True)
class Keepalive:
    """Time without a record, to tell a client that the connection lives."""

    cursor: str


# --- [SESSIONS]


class _Session(Protocol):
    @property
    def is_stopping(self) -> bool:
        """Whether the program stops."""
        ...

    async def ask(self, question: _Question, /) -> str | None:
        """Return the answer of the database, or nothing once the program stops."""
        ...

    async def hear(self, seconds: float, /) -> None:
        """Wait until the stream may have changed since the last question, or the program stops."""
        ...


@dataclass(frozen=True, slots=True)
class _BlockingSession:
    """Connection of one reader in a thread, which looks once a second whether the program stops. Psycopg keeps what arrives during a question for the next wait."""

    connection: _Blocking
    stream: str
    requested: asyncio.Event | threading.Event

    @property
    def is_stopping(self) -> bool:
        """Whether the program stops."""
        return self.requested.is_set()

    async def ask(self, question: _Question, /) -> str | None:
        """Ask the database."""
        return None if self.is_stopping else str(await scalar(self.connection, _statement(self.stream, question)))

    async def hear(self, seconds: float, /) -> None:
        """Wait for a notification of the stream."""
        until = monotonic() + seconds
        while not self.is_stopping and (left := until - monotonic()) > 0:
            if [*self.connection.notifies(timeout=min(left, 1), stop_after=1)]:
                return


class _SharedSession:
    """Connection of all readers in an event loop. Readers who ask the same share the answer, also of a read under way, as a later record is heard after it."""

    def __init__(self, stream: Stream[Any], /) -> None:
        self.readers = set[_Reader]()
        self.failure: BaseException | None = None
        self._asked = dict[_Question, asyncio.Future[str | BaseException]]()
        self._listening: asyncio.Timeout | None = None
        self.serving = asyncio.create_task(self._serve(stream.url, stream.name))
        self.serving.add_done_callback(self._end)

    def ask(self, question: _Question, /) -> asyncio.Future[str | BaseException]:
        """Interrupt the listening for a question. A refusal is of this question alone, and a lost connection of all."""
        if (known := self._asked.get(question)) is not None:
            return known
        answer: asyncio.Future[str | BaseException] = asyncio.Future()
        if self.failure is not None:
            answer.set_result(self.failure)
            return answer
        self._asked[question] = answer
        if self._listening is not None:
            self._listening.reschedule(0)
            self._listening = None
        return answer

    async def _serve(self, url: str, stream: str, /) -> Never:
        async with await AsyncConnection.connect(url, **_CONNECTION) as connection:
            await _listen(connection, stream)
            while True:
                while self._asked:
                    question = next(iter(self._asked))
                    try:
                        answer = str(await scalar(connection, _statement(stream, question)))
                    except Error as refusal:
                        if connection.closed:
                            raise
                        answer = refusal
                    self._asked.pop(question).set_result(answer)
                with suppress(TimeoutError):
                    async with asyncio.timeout(None) as self._listening:
                        async for _ in connection.notifies(stop_after=1):
                            self._wake()
                self._listening = None

    def _wake(self) -> None:
        for reader in self.readers:
            reader.wake()

    def _end(self, serving: asyncio.Task[Never], /) -> None:
        """Give a lost connection as the answer to every question, and have the readers ask."""
        if not serving.cancelled() and (failure := serving.exception()) is not None:
            self.failure = failure
            for answer in self._asked.values():
                answer.set_result(failure)
        self._wake()


class _Reader:
    """Reader of a shared session until the program stops, which hears what comes after its question."""

    def __init__(self, stream: Stream[Any], shutdown: asyncio.Event | None, /) -> None:
        """Join the session of the stream, which its first reader in an event loop opens and the last one closes."""
        self._scope = ExitStack[bool | None]()
        self._requested = self._scope.enter_context(termination() if shutdown is None else nullcontext(shutdown))
        self._stopping = asyncio.create_task(self._requested.wait())
        self._scope.callback(self._stopping.cancel)
        self._news: asyncio.Future[None] = asyncio.Future()
        key = (asyncio.get_running_loop(), str(stream.url), stream.name)
        session = _SESSIONS.get(key)
        if session is None or session.serving.done():
            session = _SESSIONS[key] = _SharedSession(stream)
        self._session = session
        session.readers.add(self)
        self._scope.callback(self._leave, key)

    @property
    def is_stopping(self) -> bool:
        """Whether the program stops."""
        return self._requested.is_set()

    async def ask(self, question: _Question, /) -> str | None:
        """Ask over the shared connection."""
        self._news = asyncio.Future()
        answer = self._session.ask(question)
        await asyncio.wait((answer, self._stopping), return_when=asyncio.FIRST_COMPLETED)
        match None if self.is_stopping else answer.result():
            case str() | None as text:
                return text
            case failure:
                raise failure

    async def hear(self, seconds: float, /) -> None:
        """Wait for a notification of the stream."""
        await asyncio.wait((self._news, self._stopping), timeout=seconds, return_when=asyncio.FIRST_COMPLETED)

    def wake(self) -> None:
        """Tell the reader that the stream may have changed."""
        if not self._news.done():
            self._news.set_result(None)

    def close(self) -> None:
        """Leave the session."""
        self._scope.close()

    def _leave(self, key: _Key, /) -> None:
        self._session.readers.remove(self)
        if not self._session.readers:
            self._session.serving.cancel()
            if _SESSIONS.get(key) is self._session:
                del _SESSIONS[key]


# --- [READING]


@dataclass(frozen=True, slots=True)
class Records[Message](Iterable[StreamItem[Message]], AsyncIterable[StreamItem[Message]]):
    """Records of a stream as they are sent. `for` reads them over a connection of its own, and `async for` shares one with all readers of the stream in its event loop."""

    stream: Stream[Message]
    after: str | None
    from_: _Position
    keepalive: timedelta
    shutdown: asyncio.Event | threading.Event | None

    @override
    def __iter__(self) -> Generator[StreamItem[Message]]:
        """Read in this thread until the program stops."""
        with blocking_termination() if self.shutdown is None else nullcontext(self.shutdown) as requested, Connection.connect(self.stream.url, **_CONNECTION) as connection:
            finished(_listen(connection, self.stream.name))
            yield from iterated(self._read(_BlockingSession(connection, self.stream.name, requested)))

    @override
    async def __aiter__(self) -> AsyncGenerator[StreamItem[Message]]:
        """Read in this event loop until the program stops or the task is cancelled. An event of threads cannot stop it, as a loop does not wait for one."""
        if isinstance(self.shutdown, threading.Event):
            raise TypeError("`async for` stops with an `asyncio.Event`")
        reader = _Reader(self.stream, self.shutdown)
        try:
            async for item in self._read(reader):
                yield item
        finally:
            reader.close()

    async def _read(self, session: _Session, /) -> AsyncGenerator[StreamItem[Message]]:
        """Read until the stream has no more, then wait for news. A read that finds nothing once a keepalive is due, as the first one is, gives it. A stop ends with the item in hand."""
        cursor, due = self.after or await session.ask(_begin(self.from_)), monotonic()
        while cursor is not None and (answer := await session.ask(cursor)) is not None:
            sent = _decode(self.stream, answer)
            for item in sent if sent or monotonic() < due else (Keepalive(cursor=cursor),):
                yield item
                if session.is_stopping:
                    return
                cursor, due = item.cursor, monotonic() + self.keepalive.total_seconds()
            if not sent:
                await session.hear(max(due - monotonic(), 0))


# --- [OPERATIONS] -----------------------------------------------------------------------


async def _listen(connection: Database, stream: str, /) -> None:
    channel = str(await scalar(connection, t"SELECT jobs.channel({stream})"))
    await execute(connection, t"LISTEN {channel:i}")


def _begin(from_: _Position, /) -> tuple[bool, int | None]:
    return from_ == "start", from_ if isinstance(from_, int) else None


def _statement(stream: str, question: _Question, /) -> Template:
    match question:
        case str(cursor):
            return t"SELECT jobs.records({stream}, {cursor})::text"
        case (from_start, position):
            return t"SELECT jobs.stream_cursor({stream}, {from_start}, {position}::bigint)"


def _decode[Message](_: Stream[Message], answer: str, /) -> Sequence[StreamRecord[Message] | Gap]:
    """Return the items of an answer, whose payloads have the type of the stream."""
    match json.loads(answer):
        case {"records": [*rows]}:
            return [
                StreamRecord(
                    cursor=row["cursor"],
                    position=row["position"],
                    id=row["id"],
                    key=row["key"],
                    sent=datetime.fromisoformat(row["sent"]),
                    headers=row["headers"],
                    payload=cast("Message", row["payload"]),
                )
                for row in rows
            ]
        case {"gap": {"resume": str(cursor), "lost": int() | None as lost}}:
            return [Gap(cursor=cursor, lost=lost)]
        case unknown:
            raise ValueError(f"The database answered {unknown!r} in place of records")


def records[Message](
    stream: Stream[Message], /, *, after: str | None = None, from_: _Position = "end", keepalive: timedelta = timedelta(seconds=15), shutdown: asyncio.Event | threading.Event | None = None
) -> Records[Message]:
    """Read a stream live, without a consumer group. Iterate with `for` or `async for`.

    Args:
        stream: Stream to read, of whose records each reader gets all.
        after: Cursor of the last item a client has seen, such as its `Last-Event-ID`. Without one, or with an empty one, reading begins at `from_`.
        from_: Where a client without a cursor begins.
        keepalive: Longest time without an item. A `Keepalive` then gives the moment to tell the client that its connection lives.
        shutdown: Ends the loop without an error once it is set, an event of threads for `for` and one of asyncio for `async for`. Without it SIGTERM does, and a web server that handles the signal still gets it. `for` outside the main thread needs it.

    Returns:
        Items that each have a `cursor` to go on from: records, gaps where records are gone, and keepalives, of which one comes at once if there is no record yet.

    Raises:
        ValueError: If no time passes between two keepalives.
    """
    if keepalive <= timedelta():
        raise ValueError(f"A keepalive takes a positive time, not {keepalive}")
    return Records(stream, after, from_, keepalive, shutdown)


@overload
def stream_cursor(connection: Connection[Any], stream: Stream[Any], from_: _Position = "end", /) -> str: ...
@overload
def stream_cursor(connection: AsyncConnection[Any], stream: Stream[Any], from_: _Position = "end", /) -> Coroutine[Any, Any, str]: ...
def stream_cursor(connection: Database, stream: Stream[Any], from_: _Position = "end", /) -> object:
    """Return the cursor of a position, for `records` to go on from.

    Take it before a page reads its state, so the client misses nothing that follows. A connection in a transaction is refused, as every reader of the stream would wait for its end.
    """
    return settled(connection, _statement(stream.name, _begin(from_)), "Take the cursor of a stream before the transaction that reads the page begins")


# --- [EXPORTS] --------------------------------------------------------------------------

__all__ = ()
