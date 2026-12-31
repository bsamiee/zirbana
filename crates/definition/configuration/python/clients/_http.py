from abc import ABC, abstractmethod
from codecs import getincrementaldecoder
from collections.abc import AsyncGenerator, AsyncIterator, Callable, Generator, Iterable, Iterator, Mapping, Sequence
from contextlib import aclosing, closing
import copy
from dataclasses import dataclass
from enum import Enum
from functools import partial
import http.cookiejar
from io import IncrementalNewlineDecoder
from json import dumps, loads
from pathlib import PurePath
from re import sub
from ssl import create_default_context, SSLContext
from typing import Any, cast, ClassVar, IO, override, Self, TypedDict, Unpack
from urllib.parse import quote, urlencode
import urllib.request
import httpx2
from zirbana.clients import Connection, Event, File, Options, UndocumentedAnswerError, UnrecognizedEvent, Upload

# --- [TYPES] ----------------------------------------------------------------------------

# --- [BODIES]


class Omitted(Enum):
    """Default of a body that can be absent and can be `null`, which is `None`."""

    OMITTED = "omitted"


OMITTED = Omitted.OMITTED

type Part = tuple[str | None, bytes | IO[bytes], str | None]


class Payload(TypedDict, total=False):
    """What `build_request` of httpx2 takes as the content of a request."""

    content: Upload
    files: list[tuple[str, Part]]


# --- [STREAMS]


@dataclass(frozen=True, slots=True)
class Frame:
    """Line or event as it arrived."""

    data: bytes
    name: str = "message"
    id: str = ""


class _LineDecoder:
    """Lines that end with a line feed alone, as U+2028 can stand in the text of a JSON document. Blank ones hold nothing."""

    def __init__(self) -> None:
        self.rest = b""

    def decode(self, chunk: bytes, /, *, final: bool = False) -> Iterable[Frame]:
        *lines, self.rest = (self.rest + chunk + (b"\n" if final else b"")).split(b"\n")
        return [Frame(line) for line in lines if line.strip()]


class _EventDecoder:
    """Server-sent events. One without `data`, and one that the end of the stream cuts, is none."""

    def __init__(self) -> None:
        self.text = IncrementalNewlineDecoder(getincrementaldecoder("utf-8-sig")("replace"), translate=True)
        self.rest = ""
        self.id = ""

    def decode(self, chunk: bytes, /, *, final: bool = False) -> Iterator[Frame]:
        *blocks, self.rest = (self.rest + self.text.decode(chunk, final)).split("\n\n")
        for block in blocks:
            fields = [(name, value.removeprefix(" ")) for name, _, value in (line.partition(":") for line in block.split("\n"))]
            stated = dict(fields)
            self.id = stated.get("id", self.id)
            if "data" in stated:
                yield Frame("\n".join(value for name, value in fields if name == "data").encode(), stated.get("event") or "message", self.id)


# --- [OPERATIONS]


class Operation[Result]:
    """Call by the table that its description gives, with the classes of its answers by status and of its events by name."""

    def __init__(self, table: str, /, **classes: Mapping[str, Callable[..., Any]]) -> None:
        self.table: Mapping[str, Any] = loads(table)
        self.classes = classes

    def request(self, http: httpx2.Client | httpx2.AsyncClient, address: str, options: Options, arguments: Mapping[str, Any], /) -> httpx2.Request:
        placed: dict[str, dict[str, str]] = {"cookie": {}, "header": {}, "path": {}, "query": {}}
        for argument, place, name, style in self.table["parameters"]:
            if members := _members(arguments[argument], style):
                placed[place][name] = _written(place, name, style, members)
        media_type, payload = self._payload(arguments.get("body", OMITTED))
        headers = httpx2.Headers({name: text for name, text in (("Accept", self.table["accept"]), ("Content-Type", media_type)) if text is not None})
        headers.update(placed["header"])
        headers.update(options.get("headers"))
        query = "&".join(placed["query"].values())
        return http.build_request(
            self.table["method"],
            f"{address}{self._target(placed['path'])}{query and f'?{query}'}",
            headers=headers,
            cookies=placed["cookie"],
            timeout=options.get("timeout", httpx2.USE_CLIENT_DEFAULT),
            **payload,
        )

    def _target(self, segments: Mapping[str, str], /) -> str:
        """Fill the arguments into the path, whose number of segments stays as it is."""
        path = self.table["path"]
        filled = sub(r"\{([^}]*)\}", lambda name: segments.get(name[1], ""), path)
        for template, segment in zip(path.split("/"), filled.split("/"), strict=True):
            if template != segment and segment in {"", ".", ".."}:
                raise ValueError(f"`{template}` in `{path}` cannot be `{segment}`, which leads to another path")
        return filled

    def _payload(self, value: Any, /) -> tuple[str | None, Payload]:
        """Encode the body by its kind. One that is omitted sends nothing, and `None` is the `null` of JSON."""
        match self.table["body"]:
            case body if body is None or value is OMITTED:
                return None, {}
            case {"kind": "form", "mediaType": media_type, "fields": fields}:
                return media_type, {"content": urlencode([(name, _encoded(kind, item)) for name, kind, _, item in _entries(value, fields)]).encode()}
            case {"kind": "multipart", "fields": fields}:
                return None, {"files": [(name, _part(kind, media_type, item)) for name, kind, media_type, item in _entries(value, fields)]}
            case body:
                return body["mediaType"], {"content": value if body["kind"] == "bytes" else _encoded(body["kind"], value)}

    # --- [ANSWERS]

    def result(self, response: httpx2.Response, /) -> Result:
        """Read the result, or raise the failure. An answer without a documented status is another one, and so is JSON that states another media type."""
        documented = self.table["results" if response.is_success else "failures"]
        status = next((status for status in _statuses(response) if status in documented), "")
        kind = documented.get(status)
        if kind is None or (kind == "json" and not (_media_type(response) or "/json").endswith(("/json", "+json"))):
            raise UndocumentedAnswerError(*_head(response), response.content)
        body = _decoded(kind, response, response.content, response.encoding or "utf-8")
        if not response.is_success:
            raise self.classes["failures"][status](*_head(response), body)
        answers = self.classes.get("results")
        return cast("Result", body if answers is None else answers[status](response.status_code, response.headers, body))

    def is_open(self, response: httpx2.Response, /) -> bool:
        """Tell the stream from an answer in its place."""
        stream = self.table["stream"]
        return response.is_success and stream["status"] in _statuses(response) and _media_type(response) == _essence(stream["mediaType"])

    def reader(self, response: httpx2.Response, /) -> Callable[..., Iterator[Result]]:
        """Read a stream that arrives in pieces. The last one is `final`, as with the decoders of `codecs`."""
        decoder = _LineDecoder() if self.table["stream"]["events"] is None else _EventDecoder()

        def read(chunk: bytes, /, *, final: bool = False) -> Iterator[Result]:
            return (cast("Result", self._item(response, frame)) for frame in decoder.decode(chunk, final=final))

        return read

    def _item(self, response: httpx2.Response, frame: Frame, /) -> Any:
        """Decode a line or an event. One without a class of its own is unrecognized, unless the description gives the data of all others a form."""
        if self.table["stream"]["events"] is None:
            return _decoded("json", response, frame.data)
        events = dict(self.table["stream"]["events"])
        event = self.classes.get("events", {}).get(frame.name, Event if None in events else UnrecognizedEvent)
        return event(_decoded(events.get(frame.name, events.get(None, "text")), response, frame.data), frame.name, frame.id)


# --- [CLIENTS]


class _CookiePolicy(http.cookiejar.DefaultCookiePolicy):
    """Policy that stores no cookie of an answer, as the next call can be for somebody else."""

    @override
    def set_ok(self, cookie: http.cookiejar.Cookie, request: urllib.request.Request) -> bool:
        return False


class _Settings(TypedDict):
    verify: SSLContext | bool
    cookies: http.cookiejar.CookieJar
    limits: httpx2.Limits
    timeout: None


type _Default = staticmethod[[], Connection]


class _Caller[Http: httpx2.Client | httpx2.AsyncClient](ABC):
    _default: ClassVar[_Default]

    def __init_subclass__(cls, /, default: Callable[[], Connection] | None = None) -> None:
        super().__init_subclass__()
        if default is not None:
            cls._default = staticmethod(default)

    def __init__(self, connection: Connection | None = None, /, *, http: Http | None = None, **options: Unpack[Options]) -> None:
        """Call the process at `connection`, by default the one that the environment names.

        `http` is a client of the app with settings of its own, which stays open when this one closes.
        """
        connection = self._default() if connection is None else connection
        self._address = connection.url.rstrip("/")
        self._options = options
        self._is_owner = http is None
        self.http = self._open(_settings(connection)) if http is None else http

    @abstractmethod
    def _open(self, settings: _Settings, /) -> Http: ...

    def _request(self, operation: Operation[Any], arguments: Mapping[str, Any], /) -> httpx2.Request:
        return operation.request(self.http, self._address, self._options, arguments)

    def with_options(self, **options: Unpack[Options]) -> Self:
        """Share the connections of this client, with other options for the calls. Headers are added to those it has, and replace those of the same name."""
        caller = copy.copy(self)
        headers = httpx2.Headers(self._options.get("headers"))
        headers.update(options.get("headers"))
        caller._options = {**self._options, **options, "headers": headers}
        caller._is_owner = False
        return caller


class Client(_Caller[httpx2.Client]):
    """Client whose calls block until the answer is there."""

    @override
    def _open(self, settings: _Settings, /) -> httpx2.Client:
        return httpx2.Client(**settings)

    def _send[Result](self, call: Operation[Result], /, **arguments: object) -> Result:
        return call.result(self.http.send(self._request(call, arguments)))

    def _follow[Item](self, stream: Operation[Item], /, **arguments: object) -> Generator[Item]:
        with closing(self.http.send(self._request(stream, arguments), stream=True)) as response:
            if not stream.is_open(response):
                response.read()
                stream.result(response)
            read = stream.reader(response)
            for chunk in response.iter_bytes():
                yield from read(chunk)
            yield from read(b"", final=True)

    def close(self) -> None:
        """Close the connections, unless they belong to a client of the app."""
        if self._is_owner:
            self.http.close()

    def __enter__(self) -> Self:
        return self

    def __exit__(self, *_: object) -> None:
        self.close()


class _BlockingStream(httpx2.AsyncByteStream):
    """Content that a client that blocks would send. It is read in the event loop, as httpx2 reads the files of a form."""

    def __init__(self, stream: Iterable[bytes], /) -> None:
        self.stream = stream

    @override
    async def __aiter__(self) -> AsyncIterator[bytes]:
        for piece in self.stream:
            yield piece


class AsyncClient(_Caller[httpx2.AsyncClient]):
    """Client whose calls are awaited."""

    @override
    def _open(self, settings: _Settings, /) -> httpx2.AsyncClient:
        return httpx2.AsyncClient(**settings)

    @override
    def _request(self, operation: Operation[Any], arguments: Mapping[str, Any], /) -> httpx2.Request:
        request = super()._request(operation, arguments)
        if not isinstance(request.stream, httpx2.AsyncByteStream):
            request.stream = _BlockingStream(request.stream)
        return request

    async def _send[Result](self, call: Operation[Result], /, **arguments: object) -> Result:
        return call.result(await self.http.send(self._request(call, arguments)))

    async def _follow[Item](self, stream: Operation[Item], /, **arguments: object) -> AsyncGenerator[Item]:
        async with aclosing(await self.http.send(self._request(stream, arguments), stream=True)) as response:
            if not stream.is_open(response):
                await response.aread()
                stream.result(response)
            read = stream.reader(response)
            async for chunk in response.aiter_bytes():
                for item in read(chunk):
                    yield item
            for item in read(b"", final=True):
                yield item

    async def aclose(self) -> None:
        """Close the connections, unless they belong to a client of the app."""
        if self._is_owner:
            await self.http.aclose()

    async def __aenter__(self) -> Self:
        return self

    async def __aexit__(self, *_: object) -> None:
        await self.aclose()


# --- [OPERATIONS] -----------------------------------------------------------------------

# --- [ENCODING]

_escape = partial(quote, safe="")


def _json(value: object, /) -> str:
    return dumps(value, ensure_ascii=False, allow_nan=False, separators=(",", ":"))


def _text(value: object, /) -> str:
    return value if isinstance(value, str) else _json(value)


def _encoded(kind: str, value: Any, /) -> bytes:
    return bytes(value) if kind == "bytes" else (_json if kind == "json" else _text)(value).encode()


def _members(value: Any, style: str, /) -> list[tuple[str, ...]]:
    match value:
        case None:
            return []
        case _ if style == "json":
            return [(_json(value),)]
        case Mapping():
            return [(str(key), _text(item)) for key, item in value.items() if item is not None]
        case Sequence() if not isinstance(value, str):
            return [(_text(item),) for item in value if item is not None]
        case _:
            return [(_text(value),)]


def _written(place: str, name: str, style: str, members: list[tuple[str, ...]], /) -> str:
    """Join the members of a value by its style. In a query that lists them apart, each is a pair of its own."""
    if (place, style) == ("query", "exploded"):
        return "&".join("=".join(map(_escape, (name, *member)[-2:])) for member in members)
    escape, separator = str if place == "header" or style == "verbatim" else _escape, "=" if style == "exploded" else ","
    joined = ",".join(separator.join(map(escape, member)) for member in members)
    return f"{_escape(name)}={joined}" if place == "query" else joined


def _entries(values: Mapping[str, Any], fields: Sequence[Sequence[Any]], /) -> Iterator[tuple[str, str, str | None, Any]]:
    """Take the fields that hold something, with an entry for each item of one that is repeated."""
    described = {name: field for name, *field in fields}
    stated = ((name, described.get(name, ("text", False, None)), value) for name, value in values.items() if value is not None)
    return ((name, kind, media_type, item) for name, (kind, is_repeated, media_type), value in stated for item in (value if is_repeated else (value,)))


def _part(kind: str, media_type: str | None, value: Any, /) -> Part:
    """Name a file as it was opened from disk. A temporary one has a number, and bytes have nothing."""
    match value:
        case File(content, name, own_type):
            opened = getattr(content, "name", None)
            return name or (PurePath(opened).name if isinstance(opened, str) else "upload"), content, own_type or media_type
        case _:
            return None, _encoded(kind, value), media_type


# --- [DECODING]


def _head(response: httpx2.Response, /) -> tuple[str, int, httpx2.Headers]:
    return f"{response.request.method} {response.request.url.raw_path.partition(b'?')[0].decode()}", response.status_code, response.headers


def _statuses(response: httpx2.Response, /) -> tuple[str, ...]:
    return str(response.status_code), f"{response.status_code // 100}XX", "default"


def _media_type(response: httpx2.Response, /) -> str:
    return _essence(response.headers.get("Content-Type", ""))


def _essence(media_type: str, /) -> str:
    return media_type.partition(";")[0].strip().lower()


def _decoded(kind: str, response: httpx2.Response, data: bytes, encoding: str = "utf-8", /) -> Any:
    try:
        match kind:
            case "json":
                return loads(data)
            case "text":
                return data.decode(encoding, "replace")
            case "bytes":
                return data
            case _:
                return None
    except (ValueError, RecursionError) as error:
        raise UndocumentedAnswerError(*_head(response), data) from error


# --- [CONNECTIONS]


def _settings(connection: Connection, /) -> _Settings:
    """Trust the authority of the connection alone, and limit neither time nor connections."""
    return {
        "verify": True if connection.authority is None else create_default_context(cafile=connection.authority),
        "cookies": http.cookiejar.CookieJar(_CookiePolicy()),
        "limits": httpx2.Limits(),
        "timeout": None,
    }
