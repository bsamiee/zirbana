"""Written by `cargo xtask generate` from `crates/definition/project/resource/connection.rs`. Change that file in place of this one."""

# flake8: noqa
# fmt: off

from collections.abc import Callable, Mapping
from dataclasses import dataclass, fields, MISSING
from functools import partial
from json import dumps
from os import environ
from re import fullmatch
from types import UnionType
from typing import Any, cast, ClassVar, Generic, get_args, get_origin, Literal, overload, override, Self, TypeVar

# --- [TYPES] ----------------------------------------------------------------------------

Message = TypeVar("Message", default=object)


class Secret(str):
    """Credential, which a driver takes as text.

    Its `repr` is `<hidden>`, also inside a printed record, list or dictionary. `print`, `str` and an f-string of the value itself show the text.
    """

    __slots__ = ()

    @override
    def __repr__(self) -> str:
        return "<hidden>"


class Port(int):
    """Port from 1 to 65535."""

    __slots__ = ()


@dataclass(frozen=True, slots=True)
class Program:
    """Program that reads connections, with the JSON Schema of its messages by the variable of each queue or stream."""

    name: str
    messages: Mapping[str, Mapping[str, object]]

    def read[Value](self, form: type[Value], variable: str, values: Mapping[str, str] | None = None, /) -> Value:
        """Read a scalar from the variable of this name, or a record from those that begin with it.

        Returns:
            Value of the form asked for.

        Raises:
            LookupError: If variables are missing or malformed. It names all of them.
        """
        value, faults = _decode(form, environ if values is None else values, variable, self.messages)
        if faults:
            advice = f": start it with `zirbana exec app:{self.name} -- <command>`" if values is None else ""
            raise LookupError(f"app {self.name} cannot read its resources: {', '.join(faults)}{advice}")
        return cast("Value", value)


@dataclass(frozen=True, slots=True, kw_only=True)
class Fixture[Connection]:
    """Resource a test leases with `fixture` of the Zirbana SDK."""

    program: Program
    record: type[Connection]
    key: str
    """Name of the resource or process in the definition."""
    variable: str = ""
    request: Mapping[str, object] | None = None
    """What the definition asks for, with folders from the definition's folder. `None` for a process."""
    local: Mapping[str, object] | None = None
    """What the definition states about the servers of a development computer."""

    @overload
    def __get__(self, instance: None, owner: type, /) -> Self: ...
    @overload
    def __get__(self, instance: object, owner: type, /) -> Connection: ...
    def __get__(self, instance: object, owner: type, /) -> object:
        """Type the member of a class of fixtures by its connection, once a test has leased the class."""
        return self

    def read(self, values: Mapping[str, str], /) -> Connection:
        """Make the connection from what the engine answers, such as `HOST` and `PORT`."""
        prefix = self.variable and f"{self.variable}_"
        return self.program.read(self.record, self.variable, {f"{prefix}{name}": text for name, text in values.items()})


@dataclass(frozen=True, slots=True, kw_only=True)
class App[Resources, Processes]:
    """App a test leases with all its resources and running processes."""

    app: str
    resources: type[Resources]
    processes: type[Processes]


@dataclass(frozen=True, slots=True)
class Unconnected:
    """Process that listens on no port."""


# --- [OPERATIONS] -----------------------------------------------------------------------


def _parse_whole(form: Callable[[str], int], least: int, most: int, text: str, /) -> int | None:
    return form(text) if fullmatch(r"0|-?[1-9][0-9]{0,18}", text) and least <= int(text) <= most else None


_SCALARS: Mapping[Any, tuple[str, Callable[[str], object]]] = {
    str: ("text", str),
    Secret: ("text", Secret),
    Port: ("a port from 1 to 65535", partial(_parse_whole, Port, 1, 65535)),
    int: ("a whole number", partial(_parse_whole, int, -(2**63), 2**63 - 1)),
    bool: ("true or false", {"true": True, "false": False}.get),
}


def _decode(form: Any, source: Mapping[str, str], variable: str, messages: Mapping[str, object], /) -> tuple[Any, tuple[str, ...]]:
    """Read a value, and what is wrong with each variable it comes from."""
    if isinstance(form, UnionType):
        return _decode(get_args(form)[0], source, variable, messages) if variable in source else (None, ())
    match _SCALARS.get(form), source.get(variable):
        case None, _:
            record, prefix = get_origin(form) or form, variable and f"{variable}_"
            parts = {item.name: _decode(item.type, source, prefix + item.name.removesuffix("_").upper(), messages) for item in fields(record) if item.default is MISSING}
            faults = tuple(fault for _, reasons in parts.values() for fault in reasons)
            declared = {item.name: messages.get(variable) for item in fields(record) if item.default is not MISSING}
            return None if faults else record(**{name: value for name, (value, _) in parts.items()}, **declared), faults
        case _, None:
            return None, (f"{variable} is not set",)
        case (expected, parse), text:
            value = parse(text)
            return value, (() if value is not None else (f"{variable} holds {dumps(text, ensure_ascii=False)}, not {expected}",))


# --- [CONNECTIONS] ----------------------------------------------------------------------


@dataclass(frozen=True, slots=True, kw_only=True)
class RelationalDatabase:
    """PostgreSQL database."""

    host: str
    port: Port
    user: str
    password: Secret
    database: str
    url: Secret
    """Direct connection, for session state, `LISTEN` and advisory locks."""
    pool_url: Secret
    """Connection through the transaction pool, for request handlers and workers."""
    read_url: Secret
    """Connection of a role that only reads, to the reader endpoint or the primary."""
    tls: bool
    """Whether the server proves its name with a certificate."""
    authority: str | None
    """File of the certificate authority to trust the server by. Absent without TLS, or when the system trusts the certificate."""


@dataclass(frozen=True, slots=True, kw_only=True)
class ObjectStorage:
    """Bucket behind the S3 API."""

    endpoint: str
    region: str
    bucket: str
    access_key_id: str
    secret_access_key: Secret
    tls: bool
    """Whether the server proves its name with a certificate."""
    authority: str | None
    """File of the certificate authority to trust the server by. Absent without TLS, or when the system trusts the certificate."""
    force_path_style: bool
    request_checksum_calculation: str
    """When an S3 client sends a checksum, `WHEN_REQUIRED` or `WHEN_SUPPORTED`."""


@dataclass(frozen=True, slots=True, kw_only=True)
class Cache:
    """Keys and channels of a cache, which can evict them."""

    host: str
    port: Port
    user: str
    password: Secret
    prefix: str
    """Start of every key and channel this app can use."""
    url: Secret
    tls: bool
    """Whether the server proves its name with a certificate."""
    authority: str | None
    """File of the certificate authority to trust the server by. Absent without TLS, or when the system trusts the certificate."""


@dataclass(frozen=True, slots=True, kw_only=True)
class KeyValue:
    """Keys and channels that stay until they are deleted or expire."""

    host: str
    port: Port
    user: str
    password: Secret
    prefix: str
    """Start of every key and channel this app can use."""
    url: Secret
    tls: bool
    """Whether the server proves its name with a certificate."""
    authority: str | None
    """File of the certificate authority to trust the server by. Absent without TLS, or when the system trusts the certificate."""


@dataclass(frozen=True, slots=True, kw_only=True)
class Queue(Generic[Message]):
    """Queue of this app alone, which sends and receives."""

    store: str
    """Service that holds the messages, such as `postgres`."""
    url: Secret
    """Direct connection, for session state, `LISTEN` and advisory locks."""
    pool_url: Secret
    """Connection through the transaction pool, for request handlers and workers."""
    name: str
    tls: bool
    """Whether the server proves its name with a certificate."""
    role: ClassVar[Literal["private"]] = "private"
    message: Mapping[str, object] | None = None
    """JSON Schema of its messages, whose type is `Message`. `None` where the definition declares none."""


@dataclass(frozen=True, slots=True, kw_only=True)
class QueueSender(Generic[Message]):
    """Queue this app sends to and another app receives from."""

    store: str
    """Service that holds the messages, such as `postgres`."""
    url: Secret
    """Direct connection, for session state, `LISTEN` and advisory locks."""
    pool_url: Secret
    """Connection through the transaction pool, for request handlers and workers."""
    name: str
    tls: bool
    """Whether the server proves its name with a certificate."""
    role: ClassVar[Literal["sender"]] = "sender"
    message: Mapping[str, object] | None = None
    """JSON Schema of its messages, whose type is `Message`. `None` where the definition declares none."""


@dataclass(frozen=True, slots=True, kw_only=True)
class QueueReceiver(Generic[Message]):
    """Queue this app receives from."""

    store: str
    """Service that holds the messages, such as `postgres`."""
    url: Secret
    """Direct connection, for session state, `LISTEN` and advisory locks."""
    pool_url: Secret
    """Connection through the transaction pool, for request handlers and workers."""
    name: str
    tls: bool
    """Whether the server proves its name with a certificate."""
    role: ClassVar[Literal["receiver"]] = "receiver"
    message: Mapping[str, object] | None = None
    """JSON Schema of its messages, whose type is `Message`. `None` where the definition declares none."""


@dataclass(frozen=True, slots=True, kw_only=True)
class Stream(Generic[Message]):
    """Event stream this app publishes and subscribes to."""

    store: str
    """Service that holds the messages, such as `postgres`."""
    url: Secret
    """Direct connection, for session state, `LISTEN` and advisory locks."""
    pool_url: Secret
    """Connection through the transaction pool, for request handlers and workers."""
    name: str
    app: str
    """Name of this app, which starts the name of each of its subscriptions."""
    tls: bool
    """Whether the server proves its name with a certificate."""
    message: Mapping[str, object] | None = None
    """JSON Schema of its messages, whose type is `Message`. `None` where the definition declares none."""


@dataclass(frozen=True, slots=True, kw_only=True)
class Identity:
    """Identity provider whose tokens this app verifies."""

    issuer: str
    discovery_url: str
    jwks_url: str
    audience: str
    """Value the `aud` claim of a token must hold."""
    tls: bool
    """Whether the server proves its name with a certificate."""


@dataclass(frozen=True, slots=True, kw_only=True)
class IdentityPublicClient:
    """Identity provider that signs users in to this app, which holds no secret."""

    issuer: str
    discovery_url: str
    jwks_url: str
    audience: str
    """Value the `aud` claim of a token must hold."""
    tls: bool
    """Whether the server proves its name with a certificate."""
    client_id: str
    callback: str
    role: ClassVar[Literal["public-client"]] = "public-client"


@dataclass(frozen=True, slots=True, kw_only=True)
class IdentityConfidentialClient:
    """Identity provider that signs users in to this app."""

    issuer: str
    discovery_url: str
    jwks_url: str
    audience: str
    """Value the `aud` claim of a token must hold."""
    tls: bool
    """Whether the server proves its name with a certificate."""
    client_id: str
    client_secret: Secret
    callback: str
    scopes: str
    """Scopes to request, separated by spaces."""
    role: ClassVar[Literal["confidential-client"]] = "confidential-client"


@dataclass(frozen=True, slots=True, kw_only=True)
class Process:
    """Process of another app."""

    host: str
    port: Port
    url: str
    tls: bool
    """Whether the server proves its name with a certificate."""
    authority: str | None
    """File of the certificate authority to trust the server by. Absent without TLS, or when the system trusts the certificate."""


@dataclass(frozen=True, slots=True, kw_only=True)
class Endpoint:
    """Process of an app that runs for a test."""

    host: str
    port: Port
    url: str
    tls: bool
    """Whether the server proves its name with a certificate."""
    authority: str | None
    """File of the certificate authority to trust the server by. Absent without TLS, or when the system trusts the certificate."""
    public_url: str
    """Address with a host name of its own, which keeps its cookies apart from those of another lease."""


type Sender[Payload = object] = Queue[Payload] | QueueSender[Payload] | Stream[Payload]


type Receiver[Payload = object] = Queue[Payload] | QueueReceiver[Payload]


type Subscriber[Payload = object] = Stream[Payload]


CONNECTIONS: Mapping[str, type] = {
    "postgres": RelationalDatabase,
    "bucket": ObjectStorage,
    "cache": Cache,
    "kv": KeyValue,
    "queue": Queue,
    "receive": Queue,
    "stream": Stream,
}
"""Record that each word of a request gives, such as `postgres`."""


__all__ = ["App", "CONNECTIONS", "Cache", "Endpoint", "Fixture", "Identity", "IdentityConfidentialClient", "IdentityPublicClient", "KeyValue", "ObjectStorage", "Port", "Process", "Program", "Queue", "QueueReceiver", "QueueSender", "Receiver", "RelationalDatabase", "Secret", "Sender", "Stream", "Subscriber", "Unconnected"]
