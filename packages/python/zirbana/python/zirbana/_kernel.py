"""The kernel of the declaring package, written by hand: the release every document states, `emit`, which prints the one document of a definition, and what builders read."""

lazy import json
from collections.abc import Mapping, Sequence
from functools import reduce
from importlib import metadata
from typing import cast

lazy from zirbana._generated import Document

__all__ = ["Row", "emit", "keyed", "version"]

version = metadata.version("zirbana")
"""Release of this package, which every document it prints states as its schema."""


class Row[R](dict[str, object]):
    """A row a builder returned with the reference it attached, which `json.dumps` and `emit` leave out of the printed document."""

    __slots__ = ("reference",)
    reference: R

    def __init__(self, row: Mapping[str, object], reference: R, /) -> None:
        """Copies `row`, so one row passed to two builders carries each one's reference, and attaches `reference`."""
        super().__init__(row)
        self.reference = reference


def emit(document: Document, /) -> None:
    """Prints `document` on stdout as JSON, leaving out each field a builder holds as `None` since its writer did not state it."""
    print(json.dumps(_stated(document)))


def keyed[V](value: V, keys: Mapping[str, object] | None, paths: Sequence[Sequence[str]], /) -> V:
    """`value` copied so each value of the map at the end of each path of keys is the key of `keys` whose value is that same object, where one key alone holds it, and the value as passed otherwise, which the document refuses at its path."""

    def named(held: object) -> object:
        match [key for key, kept in (keys or {}).items() if kept is held]:
            case [only]:
                return only
            case _:
                return held

    def at(held: object, path: Sequence[str]) -> object:
        if not isinstance(held, Mapping):
            return held
        match path:
            case []:
                return {key: named(item) for key, item in held.items()}
            case [step, *rest] if step in held:
                return {**held, step: at(held[step], rest)}
            case _:
                return held

    return cast(V, reduce(at, paths, value))


def _stated(value: object, /) -> object:
    match value:
        case Mapping():
            return frozendict((key, _stated(item)) for key, item in value.items() if item is not None)
        case [*items]:
            return tuple(_stated(item) for item in items)
        case _:
            return value
