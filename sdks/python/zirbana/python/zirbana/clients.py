"""Written by `cargo xtask generate` from `crates/definition/configuration/python/clients.py`. Change that file in place of this one."""

# flake8: noqa
# fmt: off

from collections.abc import AsyncIterable, Iterable, Mapping
from dataclasses import dataclass
from typing import final, Generic, IO, override, Protocol, TypedDict, TypeVar

# --- [TYPES] ----------------------------------------------------------------------------

# --- [REQUESTS]


class Connection(Protocol):
    """Where a process answers, as the reader of an app and a test fixture give it."""

    @property
    def url(self) -> str: ...
    @property
    def authority(self) -> str | None: ...


class Options(TypedDict, total=False):
    """What each request of a client has beside its call."""

    headers: Mapping[str, str]
    """Headers such as `Authorization`."""
    timeout: float | None
    """Seconds to wait each time the process has to send something, or `None` for no limit, which is the default."""


type Upload = bytes | Iterable[bytes] | AsyncIterable[bytes]
"""Bytes to send: whole, from a file opened for reading them, or in pieces."""


@dataclass(frozen=True, slots=True)
class File:
    """File in a form."""

    content: bytes | IO[bytes]
    """Its bytes, or a file opened for reading them."""
    name: str | None = None
    """Name the process sees. A file opened from disk has one, and others are called `upload`."""
    media_type: str | None = None
    """What the file holds, such as `image/png`. Without it, the description of the process or the name decides."""


# --- [ANSWERS]


@dataclass(frozen=True, slots=True)
class Answer[Body = object]:
    """Result of a call that has several, each with a class of its own."""

    status: int
    headers: Mapping[str, str]
    body: Body


Body_co = TypeVar("Body_co", covariant=True, default=object)


@dataclass(eq=False)
class AnswerError(Exception, Generic[Body_co]):
    """Answer that is no result. Those in the description of a process each have a class of their own."""

    request: str
    """Method and path, such as `GET /orders/7`."""
    status: int
    headers: Mapping[str, str]
    body: Body_co

    def __post_init__(self) -> None:
        self.args = (self.request, self.status, self.headers, self.body)

    @override
    def __str__(self) -> str:
        return f"{self.request} answered {self.status}"


@final
class UndocumentedAnswerError(AnswerError[bytes]):
    """Answer that the description of the process lacks, by its status or by the form of its body. A stream gives the line or event it could not read."""

    @override
    def __str__(self) -> str:
        return f"{super().__str__()}, and the description of the process has no such answer"


# --- [EVENTS]


@dataclass(frozen=True, slots=True)
class Event[Data = object]:
    """Event of a stream. Those with a name in the description of a process each have a class of their own."""

    data: Data
    name: str = "message"
    id: str = ""


@final
class UnrecognizedEvent(Event[str]):
    """Event with a name that the description of the process lacks."""


__all__ = ["Answer", "AnswerError", "Connection", "Event", "File", "Options", "UndocumentedAnswerError", "UnrecognizedEvent", "Upload"]
