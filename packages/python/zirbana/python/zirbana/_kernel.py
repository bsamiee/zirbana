"""The kernel of the declaring package, written by hand: the release every document states, and `emit`, which prints the one document of a definition."""

lazy import json
from collections.abc import Mapping
from importlib import metadata

lazy from zirbana._generated import Document

__all__ = ["emit", "version"]

version = metadata.version("zirbana")
"""Release of this package, which every document it prints states as its schema."""


def emit(document: Document, /) -> None:
    """Prints `document` on stdout as JSON, leaving out each field a builder holds as `None` since its writer did not state it."""
    print(json.dumps(_stated(document)))


def _stated(value: object, /) -> object:
    match value:
        case Mapping():
            return frozendict((key, _stated(item)) for key, item in value.items() if item is not None)
        case [*items]:
            return tuple(_stated(item) for item in items)
        case _:
            return value
