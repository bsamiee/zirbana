import asyncio
from collections.abc import AsyncIterator, Callable, Iterator
import io
import tempfile
from typing import assert_type
import httpx2
from app_resources.clients import File, UndocumentedAnswerError, UnrecognizedEvent
from app_resources.clients.orders import AsyncOrdersClient, ImportAccepted, ImportCreated, OrdersClient, ReplaceClientError, ReplaceConflictError, WatchEndEvent

# --- [TYPES] ----------------------------------------------------------------------------


class Connected:
    url = "http://localhost/"
    authority = None


# --- [FIXTURES] -------------------------------------------------------------------------


class Server:
    """Server that gives its answers in turn and keeps the last request."""

    def __init__(self, *answers: httpx2.Response) -> None:
        self.answers = iter(answers)
        self.transport = httpx2.MockTransport(self.answer)
        self.client = OrdersClient(Connected(), http=httpx2.Client(transport=self.transport))
        self.request = httpx2.Request("GET", "http://localhost")

    def answer(self, request: httpx2.Request) -> httpx2.Response:
        self.request = request
        return next(self.answers)

    @property
    def sent(self) -> tuple[str, bytes, str | None]:
        return self.request.url.raw_path.decode(), self.request.content, self.request.headers.get("content-type")


def undocumented(call: Callable[[], object]) -> UndocumentedAnswerError:
    try:
        call()
    except UndocumentedAnswerError as failure:
        return failure
    raise AssertionError


def pieces(text: str, size: int) -> Iterator[bytes]:
    data = text.encode()
    return (data[start : start + size] for start in range(0, len(data), size))


# --- [TESTS] ----------------------------------------------------------------------------


def arguments_are_written_as_their_description_says() -> None:
    server = Server(httpx2.Response(200, json=[{"name": "a"}]))
    assert server.client.list_(clients=("a,b", "c"), self_=1, class_="x", filter={"states": ["é"]})[0]["name"] == "a"
    assert server.sent[0] == "/api/clients?clients=a%2Cb,c&self=1&class=x&filter=%7B%22states%22%3A%5B%22%C3%A9%22%5D%7D"


def a_form_repeats_what_its_description_repeats() -> None:
    server = Server(httpx2.Response(202), httpx2.Response(201))
    with tempfile.TemporaryFile() as photo:
        photo.write(b"...")
        photo.seek(0)
        match server.client.import_(body={"layout": [1, 2], "photo": File(photo), "tags": ["a", "b"]}):
            case ImportAccepted(body=body):
                assert_type(body, None)
            case ImportCreated():
                raise AssertionError
        _, sent, stated = server.sent
    boundary = (stated or "").partition("boundary=")[2].encode()
    parts = [part.strip(b"\r\n") for part in sent.split(b"--" + boundary)[1:-1]]
    assert parts == [
        b'Content-Disposition: form-data; name="layout"\r\nContent-Type: application/json\r\n\r\n[1,2]',
        b'Content-Disposition: form-data; name="photo"; filename="upload"\r\nContent-Type: application/octet-stream\r\n\r\n...',
        b'Content-Disposition: form-data; name="tags"\r\n\r\na',
        b'Content-Disposition: form-data; name="tags"\r\n\r\nb',
    ]


def null_is_no_absent_body() -> None:
    server = Server(*(httpx2.Response(204) for _ in range(3)), httpx2.Response(200, json=1))
    server.client.replace(id="7")
    assert server.sent == ("/api/clients/7", b"", None)
    server.client.replace(id="7", body=None)
    assert server.sent == ("/api/clients/7", b"null", "application/json")
    server.client.replace(id="7", body={"name": "é", "zone": {}})
    assert server.sent == ("/api/clients/7", '{"name":"é","zone":{}}'.encode(), "application/json")
    assert server.client.deprecated_(id="7", body=None) == 1  # ty: ignore[deprecated]
    assert server.sent == ("/api/clients/7", b"", None)


def an_answer_is_what_its_status_and_content_say() -> None:
    server = Server(
        httpx2.Response(409, text="taken"),
        httpx2.Response(422, json={}),
        httpx2.Response(200),
        httpx2.Response(422, html="<p>"),
        httpx2.Response(422, content=b"{}"),
        httpx2.Response(200, headers={"content-type": "application/json"}),
    )
    for expected in (ReplaceConflictError, ReplaceClientError):
        try:
            server.client.replace(id="7")
        except (ReplaceConflictError, ReplaceClientError) as failure:
            assert (type(failure), failure.body) == (expected, None if expected is ReplaceConflictError else {})
        else:
            raise AssertionError
    assert undocumented(lambda: server.client.replace(id="7")).status == 200
    assert undocumented(lambda: server.client.replace(id="7")).body == b"<p>"
    try:
        server.client.replace(id="7")
    except ReplaceClientError as failure:
        assert failure.body.get("owner") is None
    assert undocumented(server.client.list_).body == b""


def events_arrive_whole() -> None:
    stream = {"content-type": "text/event-stream; charset=utf-8"}
    text = "\ufeffid: 1\r\n: hidden\r\nevent: end\r\ndata\r\n\r\nevent: end\r\n\r\nevent: later\r\ndata: é\r\ndata:  b\r\n\r\ndata: cut\r\n"
    for size in (1, 2, 3, 1000):
        server = Server(httpx2.Response(200, headers=stream, content=pieces(text, size)))
        assert [*server.client.watch()] == [WatchEndEvent("", "end", "1"), UnrecognizedEvent("é\n b", "later", "1")]
    large = "x" * (1 << 21)
    assert [event.data for event in Server(httpx2.Response(200, headers=stream, content=pieces(f"data: {large}\r\r", 1 << 16))).client.watch()] == [large]
    zones = Server(httpx2.Response(200, headers=stream, content=pieces('event: any\ndata: {"owner":{"name":"a"}}\n\ndata: {\n\n', 5))).client.clients_(body="x")
    zone = next(zones)
    assert (zone.name, zone.data["owner"]["name"]) == ("any", "a")
    assert undocumented(lambda: next(zones)).body == b"{"
    assert undocumented(lambda: next(Server(httpx2.Response(200, json=[])).client.watch())).body == b"[]"


async def uploads_state_their_length_to_both_kinds_of_client() -> None:
    async def later() -> AsyncIterator[bytes]:
        yield b"one"

    server = Server(*(httpx2.Response(200, json=3) for _ in range(4)))
    awaited = AsyncOrdersClient(Connected(), http=httpx2.AsyncClient(transport=server.transport))
    file = io.BytesIO(b"---one")
    file.seek(3)
    assert server.client.upload(body=file) == 3
    assert (server.request.content, server.request.headers["content-length"]) == (b"one", "3")
    file.seek(3)
    assert await awaited.upload(body=file) == 3
    assert (server.request.content, server.request.headers["content-length"]) == (b"one", "3")
    for body in (iter((b"o", b"ne")), later()):
        assert await awaited.upload(body=body) == 3
        assert (server.request.content, server.request.headers["transfer-encoding"]) == (b"one", "chunked")


# --- [ENTRY_POINTS] ---------------------------------------------------------------------

arguments_are_written_as_their_description_says()
a_form_repeats_what_its_description_repeats()
null_is_no_absent_body()
an_answer_is_what_its_status_and_content_say()
events_arrive_whole()
asyncio.run(uploads_state_their_length_to_both_kinds_of_client())
