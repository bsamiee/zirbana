"""Read a stream live as the table of all SDKs says, in a thread and in an event loop."""

import asyncio
from collections.abc import AsyncIterator, Callable, Generator, Iterator, Mapping, Sequence
from contextlib import aclosing, contextmanager, nullcontext
from datetime import datetime, timedelta, UTC
from itertools import islice
import json
from pathlib import Path
import signal
import socket
from string.templatelib import Template
import threading
import time
from typing import Any, Final
from psycopg import AsyncConnection, Connection, DatabaseError
from psycopg.pq import TransactionStatus
import pytest
from starlette.applications import Starlette
from starlette.requests import Request
from starlette.responses import StreamingResponse
from starlette.routing import Route
import uvicorn
from zirbana.connections import Secret, Stream
from zirbana.jobs import Gap, Keepalive, records, stream_cursor, StreamItem, StreamRecord

# --- [VALUES] ---------------------------------------------------------------------------

TABLE: Final[Mapping[str, Any]] = json.loads((Path(__file__).parents[2] / "streams.json").read_text(encoding="utf-8"))
STREAM: Final[Stream[Any]] = Stream(**TABLE["stream"] | {name: Secret(TABLE["stream"][name]) for name in ("url", "pool_url")})
EMPTY: Final[Mapping[str, Any]] = {"records": []}

# --- [TYPES] ----------------------------------------------------------------------------


class Server:
    """Server that answers by the pages of a row, and announces a late one once somebody has missed it."""

    def __init__(self, pages: Sequence[Mapping[str, Any]], begins: Mapping[str, Any] | None = None) -> None:
        """Start before anybody has asked."""
        self.pages = {page["after"]: page for page in pages}
        self.begins = begins
        self.missed = [page["after"] for page in pages if page.get("is_late")]
        self.asked: list[str] = []
        self.opened: list[str] = []
        self.connection: Any = None

    def answer(self, statement: Template) -> str:
        """Answer one of the three functions."""
        text, values = "".join(statement.strings), [value.value for value in statement.interpolations]
        match values:
            case [str(name)] if "jobs.channel" in text and name == STREAM.name:
                return str(TABLE["channel"])
            case [str(name), bool(from_start), position] if "jobs.stream_cursor" in text and self.begins is not None:
                assert (name, from_start, position) == (STREAM.name, self.begins["from_start"], self.begins["at_position"])
                return str(self.begins["cursor"])
            case [str(name), str(after)] if "jobs.records" in text and name == STREAM.name:
                assert self.connection.execute.called, "The stream was read before anybody listened"
                self.asked.append(after)
                page = self.pages.get(after, {})
                if "fails" in page:
                    refusal = DatabaseError(page["fails"])
                    refusal.sqlstate = page["fails"]
                    raise refusal
                return json.dumps(EMPTY if after in self.missed else page.get("answer", EMPTY))
            case _:
                return pytest.fail(f"The server was asked {text} with {values}")

    def announce(self) -> bool:
        """Send a page that somebody has missed, and tell whether there was one."""
        sent = next((after for after in self.missed if after in self.asked), None)
        if sent is not None:
            self.missed.remove(sent)
        return sent is not None

    def notifies(self, *, timeout: float, stop_after: int) -> Iterator[object]:
        """Notify a thread, or let its time pass."""
        if self.announce():
            yield stop_after
        else:
            time.sleep(timeout)

    async def notifies_async(self, *, stop_after: int) -> AsyncIterator[object]:
        """Notify a task, or let it wait until it has something to ask."""
        if self.announce():
            yield stop_after
        else:
            await asyncio.Event().wait()


# --- [OPERATIONS] -----------------------------------------------------------------------


def event(item: StreamRecord[Any] | Gap | Keepalive) -> dict[str, Any]:
    """Write an item as the table does."""
    match item:
        case StreamRecord():
            sent = item.sent.astimezone(UTC).isoformat(timespec="milliseconds").replace("+00:00", "Z")
            return {"record": item.cursor, "position": item.position, "id": item.id, "key": item.key, "sent": sent, "headers": item.headers, "payload": item.payload}
        case Gap():
            return {"gap": item.cursor, "lost": item.lost}
        case Keepalive():
            return {"keepalive": item.cursor}


# --- [FIXTURES] -------------------------------------------------------------------------


@pytest.fixture
def start(connection: Callable[..., Any], monkeypatch: pytest.MonkeyPatch) -> Callable[..., Server]:
    """Put a server behind the URL of the stream."""

    def serve(kind: type[Connection[Any] | AsyncConnection[Any]], pages: Sequence[Mapping[str, Any]], begins: Mapping[str, Any] | None = None) -> Server:
        server = Server(pages, begins)
        server.connection = connection(kind, nullcontext(), server.answer)
        server.connection.closed = False
        server.connection.notifies = server.notifies if kind is Connection else server.notifies_async

        def connect(url: str, **_: object) -> nullcontext[Any]:
            server.opened.append(url)
            return nullcontext(server.connection)

        async def connect_async(url: str, **_: object) -> nullcontext[Any]:
            await asyncio.sleep(0)
            return connect(url)

        monkeypatch.setattr(kind, "connect", connect if kind is Connection else connect_async)
        return server

    return serve


# --- [TESTS] ----------------------------------------------------------------------------


@pytest.mark.parametrize("kind", [Connection, AsyncConnection])
@pytest.mark.parametrize("row", [pytest.param(row, id=row["name"]) for row in TABLE["reads"]])
def test_a_client_gets_each_item_of_a_stream_once(start: Callable[..., Server], kind: type[Connection[Any] | AsyncConnection[Any]], row: Mapping[str, Any]) -> None:
    """Read until the row has no more events, or until its server fails."""
    server = start(kind, row["pages"], row.get("begins"))
    reading = records(STREAM, after=row.get("after"), from_=row.get("from", "end"), keepalive=timedelta(milliseconds=row.get("keepalive_milliseconds", 60_000)))
    seen: list[dict[str, Any]] = []

    def is_over(item: StreamRecord[Any] | Gap | Keepalive) -> bool:
        seen.append(event(item))
        return "fails" not in row and len(seen) == len(row["events"])

    async def read_async() -> None:
        async with aclosing(aiter(reading)) as items:
            async for item in items:
                if is_over(item):
                    return

    def read() -> None:
        if kind is AsyncConnection:
            asyncio.run(read_async())
        else:
            next(item for item in reading if is_over(item))

    if "fails" in row:
        with pytest.raises(DatabaseError) as failure:
            read()
        assert failure.value.sqlstate == row["fails"]
    else:
        read()

    assert seen == row["events"]
    assert server.opened == [STREAM.url]
    assert [value.value for value in server.connection.execute.call_args.args[0].interpolations] == [TABLE["channel"]]


@pytest.mark.parametrize("kind", [Connection, AsyncConnection])
def test_a_quiet_stream_is_read_once_for_each_keepalive(start: Callable[..., Server], kind: type[Connection[Any] | AsyncConnection[Any]]) -> None:
    """Take the keepalive that comes at once, and two that come after their time."""
    server = start(kind, [])
    reading = records(STREAM, after="g/7", keepalive=timedelta(milliseconds=20))

    async def read_async() -> None:
        async with aclosing(aiter(reading)) as items:
            for _ in range(3):
                await anext(items)

    if kind is AsyncConnection:
        asyncio.run(read_async())
    else:
        assert len([*islice(reading, 3)]) == 3

    assert server.asked == ["g/7"] * 3
    with pytest.raises(ValueError, match="positive"):
        records(STREAM, keepalive=timedelta())


@pytest.mark.parametrize("kind", [Connection, AsyncConnection])
def test_a_page_that_takes_a_cursor_holds_up_no_reader(connection: Callable[..., Any], kind: type[Connection[Any] | AsyncConnection[Any]]) -> None:
    """End the transaction of the cursor before the page goes on, and refuse to take one in the transaction of the page."""
    seen = list[str]()

    @contextmanager
    def transaction() -> Generator[None]:
        seen.append("begin")
        try:
            yield
        finally:
            seen.append("commit")

    def answer(statement: Template) -> str:
        seen.append("ask")
        return "g/7" if "jobs.stream_cursor" in "".join(statement.strings) else ""

    page = connection(kind, transaction(), answer)
    cursor: Any = stream_cursor(page, STREAM)

    assert (cursor if isinstance(cursor, str) else asyncio.run(cursor)) == "g/7"
    assert seen == ["begin", "ask", "commit"]
    page.info.transaction_status = TransactionStatus.INTRANS
    with pytest.raises(RuntimeError):
        stream_cursor(page, STREAM)


@pytest.mark.parametrize("kind", [Connection, AsyncConnection])
def test_an_event_of_the_program_ends_a_reader_that_waits(start: Callable[..., Server], kind: type[Connection[Any] | AsyncConnection[Any]]) -> None:
    """Set the event while nothing is sent, and end the loop without an error and without another keepalive."""
    start(kind, [])

    async def read_async() -> list[object]:
        shutdown = asyncio.Event()
        asyncio.get_running_loop().call_later(0.05, shutdown.set)
        return [item async for item in records(STREAM, after="g/7", shutdown=shutdown)]

    def read() -> list[object]:
        shutdown = threading.Event()
        threading.Timer(0.05, shutdown.set).start()
        return [*records(STREAM, after="g/7", shutdown=shutdown)]

    assert (asyncio.run(read_async()) if kind is AsyncConnection else read()) == [Keepalive(cursor="g/7")]


@pytest.mark.parametrize("kind", [Connection, AsyncConnection])
def test_a_reader_that_stops_leaves_the_rest_of_its_page(start: Callable[..., Server], kind: type[Connection[Any] | AsyncConnection[Any]]) -> None:
    """Stop while a slow browser takes the first of two records that were read together."""
    sent = [{"cursor": f"g/{position}", "position": position, "id": "a", "key": None, "sent": "2026-12-24T08:00:01Z", "headers": {}, "payload": 1} for position in (8, 9)]
    start(kind, [{"after": "g/7", "answer": {"records": sent}}])
    shutdown = asyncio.Event() if kind is AsyncConnection else threading.Event()
    reading = records(STREAM, after="g/7", shutdown=shutdown)
    seen = list[str]()

    def take(item: StreamItem[Any]) -> None:
        seen.append(item.cursor)
        shutdown.set()

    async def read_async() -> None:
        async for item in reading:
            take(item)

    if kind is AsyncConnection:
        asyncio.run(read_async())
    else:
        for item in reading:
            take(item)

    assert seen == ["g/8"]


def test_a_web_server_that_owns_sigterm_ends_its_event_streams_and_exits(start: Callable[..., Server]) -> None:
    """Stop uvicorn, which waits for open responses without a limit, while a browser waits for the next record."""
    start(AsyncConnection, [])
    handled = list[int]()

    async def lines() -> AsyncIterator[str]:
        async for item in records(STREAM, after="g/7"):
            yield f"id: {item.cursor}\n\n"

    async def events(_: Request) -> StreamingResponse:
        await asyncio.sleep(0)
        return StreamingResponse(lines(), media_type="text/event-stream")

    async def visit() -> bytes:
        listener = socket.create_server(("127.0.0.1", 0))
        address, port = listener.getsockname()
        serving = asyncio.create_task(uvicorn.Server(uvicorn.Config(Starlette(routes=[Route("/", events)]), log_config=None)).serve(sockets=[listener]))
        async with asyncio.timeout(20):
            reader, writer = await asyncio.open_connection(address, port)
            writer.write(b"GET / HTTP/1.1\r\nHost: shop\r\n\r\n")
            await reader.readuntil(b"id: g/7\n\n")
            signal.raise_signal(signal.SIGTERM)
            rest = await reader.read()
            await serving
            writer.close()
            await writer.wait_closed()
        return rest

    previous = signal.signal(signal.SIGTERM, lambda number, _: handled.append(number))
    try:
        rest = asyncio.run(visit())
    finally:
        signal.signal(signal.SIGTERM, previous)

    assert rest.endswith(b"0\r\n\r\n")
    assert handled == [signal.SIGTERM]


def test_readers_at_one_cursor_cost_one_read(start: Callable[..., Server]) -> None:
    """Open twenty readers at once, as browsers do when a release replaces the copy that served them."""
    server = start(AsyncConnection, [])

    async def visit() -> None:
        readers = [aiter(records(STREAM, after="g/7")) for _ in range(20)]
        assert await asyncio.gather(*map(anext, readers)) == [Keepalive(cursor="g/7")] * 20
        for reader in readers:
            await reader.aclose()

    asyncio.run(visit())

    assert (server.asked, server.opened) == (["g/7"], [STREAM.url])


def test_readers_share_a_session_that_outlives_the_wrong_cursor_of_one(start: Callable[..., Server]) -> None:
    """Refuse the cursor of one client while another waits, and open the next session once both have left."""
    sent = {"cursor": "g/8", "position": 8, "id": "a", "key": None, "sent": datetime.now(UTC).isoformat(), "headers": {}, "payload": 1}
    server = start(AsyncConnection, [{"after": "g/7", "is_late": True, "answer": {"records": [sent]}}, {"after": "no cursor", "fails": "JB003"}])

    async def read() -> list[str]:
        async with aclosing(aiter(records(STREAM, after="g/7"))) as patient, aclosing(aiter(records(STREAM, after="no cursor"))) as wrong:
            first = await anext(patient)
            with pytest.raises(DatabaseError):
                await anext(wrong)
            return [first.cursor, (await anext(patient)).cursor]

    async def visit() -> None:
        assert await read() == ["g/7", "g/8"]
        assert len(server.opened) == 1
        async with aclosing(aiter(records(STREAM, after="g/7"))) as late:
            await anext(late)
        assert len(server.opened) == 2

    asyncio.run(visit())


# --- [CSHARP]


def test_csharp_clients_get_each_item_of_a_stream_once(dotnet: Callable[..., Any]) -> None:
    """Play every row over real connections to a stand-in for PostgreSQL, which nobody listens to in the end."""

    def begun(row: Mapping[str, Any]) -> list[list[str | None]]:
        match row:
            case {"begins": {"from_start": bool(from_start), "at_position": position}}:
                return [[STREAM.name, json.dumps(from_start), None if position is None else str(position)]]
            case _:
                return []

    seen = dotnet("streams", Path(__file__).parents[2] / "streams.json")

    assert seen == [{"events": row["events"], "fails": row.get("fails"), "begun": begun(row)} for row in TABLE["reads"]]


def test_csharp_readers_share_a_query_and_pass_a_payload_that_is_not_of_their_type(dotnet: Callable[..., Any]) -> None:
    """Wake twenty readers at one cursor with a record that none of them can decode, and leave each at its place."""
    assert dotnet("readers", Path(__file__).parents[2] / "streams.json") == {"is_shared": True, "records": 20, "unreadable": 20}


def test_a_csharp_reader_ends_without_an_error_at_the_stop_of_its_program(dotnet: Callable[..., Any]) -> None:
    """Stop one reader that waits without a keepalive and cancel another, and leave no session behind either."""
    assert dotnet("ended") == ["end", "cancelled"]
