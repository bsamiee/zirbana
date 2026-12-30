from abc import ABC, abstractmethod
from codecs import getincrementaldecoder
from collections.abc import AsyncGenerator, AsyncIterator, Callable, Generator, Iterable, Iterator, Mapping, Sequence
from contextlib import aclosing, closing
import copy
from dataclasses import dataclass, field, KW_ONLY
from enum import Enum
from functools import partial
import http.cookiejar
from io import IncrementalNewlineDecoder
from json import dumps, loads
from pathlib import PurePath
from re import sub
from ssl import create_default_context, SSLContext
from typing import Any, cast, ClassVar, IO, override, Protocol, Self, TypedDict, Unpack
from urllib.parse import quote, urlencode
import urllib.request
import httpx2
from zirbana.clients import Answer, AnswerError, Connection, Event, File, Options, UndocumentedAnswerError, UnrecognizedEvent, Upload

# --- [TYPES] ----------------------------------------------------------------------------


class Content(Enum):
    """Form of a body, a field or an event."""

    JSON = "json"
    TEXT = "text"
    BYTES = "bytes"
    NOTHING = "nothing"

    def encode(self, value: Any, /) -> bytes:
        match self:
            case Content.JSON:
                return _json(value).encode()
            case Content.TEXT:
                return _text(value).encode()
            case Content.BYTES:
                return bytes(value)
            case Content.NOTHING:
                return b""

    def decode(self, data: bytes, encoding: str = "utf-8", /) -> Any:
        match self:
            case Content.JSON:
                return loads(data)
            case Content.TEXT:
                return data.decode(encoding, "replace")
            case Content.BYTES:
                return data
            case Content.NOTHING:
                return None


JSON, TEXT, BYTES, NOTHING = Content

# --- [PARAMETERS]

type Scalar = str | float | None

type Argument = Scalar | Sequence[Scalar] | Mapping[str, Scalar]


class Style(Enum):
    """Form of a value in an address or a header."""

    DELIMITED = "delimited"
    EXPLODED = "exploded"
    JSON = "json"
    VERBATIM = "verbatim"

    def members(self, value: Argument, /) -> list[tuple[str, ...]]:
        match self, value:
            case _, None:
                return []
            case Style.JSON, _:
                return [(_json(value),)]
            case _, str():
                return [(value,)]
            case _, Mapping():
                return [(str(key), _text(item)) for key, item in value.items() if item is not None]
            case _, Sequence():
                return [(_text(item),) for item in value if item is not None]
            case _:
                return [(_text(value),)]

    def join(self, value: Argument, escape: Callable[[str], str], /) -> str | None:
        separator, write = "=" if self is Style.EXPLODED else ",", str if self is Style.VERBATIM else escape
        members = self.members(value)
        return ",".join(separator.join(map(write, member)) for member in members) if members else None


_escape = partial(quote, safe="")


@dataclass(frozen=True, slots=True)
class Parameter:
    """Where a request has an argument, and in which form."""

    name: str
    style: Style = Style.DELIMITED

    def write(self, value: Argument, /) -> str | None:
        return self.style.join(value, _escape)


class Path(Parameter):
    """Parameter in the path of the address."""


class Cookie(Parameter):
    """Parameter in the header `Cookie`."""


class Header(Parameter):
    """Parameter in a header of its own."""

    @override
    def write(self, value: Argument, /) -> str | None:
        return self.style.join(value, str)


@dataclass(frozen=True, slots=True)
class Query(Parameter):
    """Parameter behind the path, where a list or an object has a pair for each of its members unless its style joins them."""

    style: Style = Style.EXPLODED

    @override
    def write(self, value: Argument, /) -> str | None:
        if self.style is Style.EXPLODED:
            return "&".join("=".join(map(_escape, (self.name, *member)[-2:])) for member in self.style.members(value)) or None
        joined = self.style.join(value, _escape)
        return None if joined is None else f"{_escape(self.name)}={joined}"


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


@dataclass(frozen=True, slots=True)
class Field:
    """Form of a field, which is text unless its description says otherwise."""

    content: Content = Content.TEXT
    media_type: str | None = None
    is_repeated: bool = False

    def part(self, value: object, /) -> Part:
        match value:
            case File(content, name, media_type):
                return name or _file_name(content), content, media_type or self.media_type
            case _:
                return None, self.content.encode(value), self.media_type or ("application/json" if self.content is Content.JSON else None)


type Fields = Mapping[str, Field]


@dataclass(frozen=True, slots=True)
class Body:
    """What a request sends. A call whose argument is `absent` sends nothing."""

    headers: Mapping[str, str]
    encode: Callable[[Any], Payload]
    absent: Omitted | None = None

    @classmethod
    def json(cls, media_type: str = "application/json", /, *, absent: Omitted | None = OMITTED) -> Self:
        return cls({"Content-Type": media_type}, lambda value: {"content": Content.JSON.encode(value)}, absent)

    @classmethod
    def text(cls, media_type: str, /) -> Self:
        return cls({"Content-Type": f"{media_type}; charset=utf-8"}, lambda value: {"content": Content.TEXT.encode(value)})

    @classmethod
    def binary(cls, media_type: str, /) -> Self:
        return cls({"Content-Type": media_type}, lambda value: {"content": value})

    @classmethod
    def form(cls, fields: Fields, /) -> Self:
        def encode(values: Mapping[str, object]) -> Payload:
            return {"content": urlencode([(name, form.content.encode(value)) for name, form, value in _entries(values, fields)]).encode()}

        return cls({"Content-Type": "application/x-www-form-urlencoded"}, encode)

    @classmethod
    def multipart(cls, fields: Fields, /) -> Self:
        return cls({}, lambda values: {"files": [(name, form.part(value)) for name, form, value in _entries(values, fields)]})


NO_BODY = Body({}, lambda _: {})


# --- [OPERATIONS]

type Answers[Record] = Mapping[int | str, tuple[Content, Record]]
"""Form of each documented answer by its status, `4XX` or `default`, with the class that holds it."""


@dataclass(frozen=True, slots=True)
class Operation:
    """What a described call sends and which failures it documents."""

    method: str
    path: str
    parameters: Mapping[str, Parameter] = field(default_factory=dict[str, Parameter])
    _: KW_ONLY
    body: Body = NO_BODY
    accept: str | None = "application/json"
    failures: Answers[type[AnswerError[Any]]] = field(default_factory=dict[int | str, tuple[Content, type[AnswerError[Any]]]])

    def request(self, http: httpx2.Client | httpx2.AsyncClient, address: str, options: Options, arguments: Mapping[str, Any], /) -> httpx2.Request:
        written = [(parameter, text) for name, parameter in self.parameters.items() if (text := parameter.write(arguments[name])) is not None]

        def placed(place: type[Parameter]) -> dict[str, str]:
            return {parameter.name: text for parameter, text in written if isinstance(parameter, place)}

        content = arguments.get("body")
        body = NO_BODY if content is self.body.absent else self.body
        headers = httpx2.Headers({**({} if self.accept is None else {"Accept": self.accept}), **body.headers})
        headers.update(placed(Header))
        headers.update(options.get("headers"))
        query = "&".join(placed(Query).values())
        return http.build_request(
            self.method,
            f"{address}{self._target(placed(Path))}{query and f'?{query}'}",
            headers=headers,
            cookies=placed(Cookie),
            timeout=options.get("timeout", httpx2.USE_CLIENT_DEFAULT),
            **body.encode(content),
        )

    def _target(self, segments: Mapping[str, str], /) -> str:
        """Fill the arguments into the path, whose number of segments stays as it is."""
        filled = sub(r"\{(\w+)\}", lambda name: segments.get(name[1], ""), self.path)
        for template, segment in zip(self.path.split("/"), filled.split("/"), strict=True):
            if template != segment and segment in {"", ".", ".."}:
                raise ValueError(f"`{template}` in `{self.path}` cannot be `{segment}`, which leads to another path")
        return filled

    def failure(self, response: httpx2.Response, /) -> AnswerError[Any]:
        """Name the failure that the description has for this answer."""
        match None if response.is_success else _documented(self.failures, response):
            case None:
                return UndocumentedAnswerError(*_head(response), response.content)
            case content, error:
                return error(*_head(response), _read(content, response))


@dataclass(frozen=True, slots=True, kw_only=True)
class Call[Result](Operation):
    """Operation that answers once."""

    results: Answers[type[Answer[Any]] | None]

    def result(self, response: httpx2.Response, /) -> Result:
        """Read the result, or raise the failure."""
        if not response.is_success or (documented := _documented(self.results, response)) is None:
            raise self.failure(response)
        content, answer = documented
        body = _read(content, response)
        return cast("Result", body if answer is None else answer(response.status_code, response.headers, body))


# --- [STREAMS]


@dataclass(frozen=True, slots=True)
class Frame:
    """Line or event as it arrived."""

    data: bytes
    name: str = "message"
    id: str = ""


class Decoder(Protocol):
    """Decoder of a stream that takes its bytes in pieces, as those of `codecs` do."""

    def decode(self, chunk: bytes, /, *, final: bool = False) -> Iterable[Frame]: ...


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


@dataclass(frozen=True, slots=True, kw_only=True)
class Stream[Item](Operation, ABC):
    """Operation that answers with one item after the other. `opening` is the status and the media type it begins with."""

    opening: tuple[int | str, str]

    @abstractmethod
    def decoder(self) -> Decoder: ...

    @abstractmethod
    def item(self, response: httpx2.Response, frame: Frame, /) -> Item: ...

    def is_open(self, response: httpx2.Response, /) -> bool:
        """Tell the stream from an answer in its place."""
        status, media_type = self.opening
        return response.is_success and _stated({status: media_type}, response) is not None and _media_type(response) == _essence(media_type)

    def items(self, response: httpx2.Response, frames: Iterable[Frame], /) -> Iterator[Item]:
        return (self.item(response, frame) for frame in frames)


class Lines[Item](Stream[Item]):
    """Operation that answers with a JSON document in each line."""

    @override
    def decoder(self) -> Decoder:
        return _LineDecoder()

    @override
    def item(self, response: httpx2.Response, frame: Frame, /) -> Item:
        return cast("Item", _decoded(Content.JSON, response, frame.data))


@dataclass(frozen=True, slots=True, kw_only=True)
class Events[Item](Stream[Item]):
    """Operation that answers with server-sent events. Those without a class of their own are unrecognized, unless the description gives their data a form."""

    events: Mapping[str, tuple[Content, type[Event[Any]]]] = field(default_factory=dict[str, tuple[Content, type[Event[Any]]]])
    others: tuple[Content, type[Event[Any]]] = (Content.TEXT, UnrecognizedEvent)

    @override
    def decoder(self) -> Decoder:
        return _EventDecoder()

    @override
    def item(self, response: httpx2.Response, frame: Frame, /) -> Item:
        content, event = self.events.get(frame.name, self.others)
        return cast("Item", event(_decoded(content, response, frame.data), frame.name, frame.id))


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

    def _request(self, operation: Operation, arguments: Mapping[str, Any], /) -> httpx2.Request:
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

    def _send[Result](self, call: Call[Result], /, **arguments: object) -> Result:
        return call.result(self.http.send(self._request(call, arguments)))

    def _follow[Item](self, stream: Stream[Item], /, **arguments: object) -> Generator[Item]:
        with closing(self.http.send(self._request(stream, arguments), stream=True)) as response:
            if not stream.is_open(response):
                response.read()
                raise stream.failure(response)
            decoder = stream.decoder()
            for chunk in response.iter_bytes():
                yield from stream.items(response, decoder.decode(chunk))
            yield from stream.items(response, decoder.decode(b"", final=True))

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
    def _request(self, operation: Operation, arguments: Mapping[str, Any], /) -> httpx2.Request:
        request = super()._request(operation, arguments)
        if not isinstance(request.stream, httpx2.AsyncByteStream):
            request.stream = _BlockingStream(request.stream)
        return request

    async def _send[Result](self, call: Call[Result], /, **arguments: object) -> Result:
        return call.result(await self.http.send(self._request(call, arguments)))

    async def _follow[Item](self, stream: Stream[Item], /, **arguments: object) -> AsyncGenerator[Item]:
        async with aclosing(await self.http.send(self._request(stream, arguments), stream=True)) as response:
            if not stream.is_open(response):
                await response.aread()
                raise stream.failure(response)
            decoder = stream.decoder()
            async for chunk in response.aiter_bytes():
                for item in stream.items(response, decoder.decode(chunk)):
                    yield item
            for item in stream.items(response, decoder.decode(b"", final=True)):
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


def _json(value: object, /) -> str:
    return dumps(value, ensure_ascii=False, allow_nan=False, separators=(",", ":"))


def _text(value: object, /) -> str:
    return value if isinstance(value, str) else _json(value)


def _entries(values: Mapping[str, Any], fields: Fields, /) -> Iterator[tuple[str, Field, Any]]:
    stated = ((name, fields.get(name, Field()), value) for name, value in values.items() if value is not None)
    return ((name, form, item) for name, form, value in stated for item in (value if form.is_repeated else (value,)))


def _file_name(content: object, /) -> str:
    """Name a file that was opened from disk. A temporary one has a number, and bytes have nothing."""
    name = getattr(content, "name", None)
    return PurePath(name).name if isinstance(name, str) else "upload"


# --- [DECODING]


def _head(response: httpx2.Response, /) -> tuple[str, int, httpx2.Headers]:
    return f"{response.request.method} {response.request.url.raw_path.partition(b'?')[0].decode()}", response.status_code, response.headers


def _media_type(response: httpx2.Response, /) -> str:
    return _essence(response.headers.get("Content-Type", ""))


def _essence(media_type: str, /) -> str:
    return media_type.partition(";")[0].strip().lower()


def _stated[Value](answers: Mapping[int | str, Value], response: httpx2.Response, /) -> Value | None:
    """Find what the description has for the status of an answer."""
    status = response.status_code
    return next((answers[key] for key in (status, f"{status // 100}XX", "default") if key in answers), None)


def _documented[Record](answers: Answers[Record], response: httpx2.Response, /) -> tuple[Content, Record] | None:
    """Find the answer by its status. One whose description has JSON is another when it states another media type."""
    documented = _stated(answers, response)
    is_other = documented is not None and documented[0] is Content.JSON and not (_media_type(response) or "/json").endswith(("/json", "+json"))
    return None if is_other else documented


def _read(content: Content, response: httpx2.Response, /) -> Any:
    return _decoded(content, response, response.content, response.encoding or "utf-8")


def _decoded(content: Content, response: httpx2.Response, data: bytes, encoding: str = "utf-8", /) -> Any:
    try:
        return content.decode(data, encoding)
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
