"""The kernel of the declaring package, written by hand: the release every document states, `emit`, which prints the one document of a definition, and what builders read."""

lazy import json
import os
import sys
from collections.abc import Iterator, Mapping, Sequence
from functools import cache, reduce
from importlib import metadata
from typing import cast

lazy from zirbana._generated import Document

__all__ = ["Row", "emit", "keyed", "version", "written"]

version = metadata.version("zirbana")
"""Release of this package, which every document it prints states as its schema."""

_written: dict[int, tuple[object, str, int]] = {}
"""Each record a builder returned, by its `id`, held so no other value takes that `id`, with the file and line of the call that built it."""


class Row[R](dict[str, object]):
    """A row a builder returned with the reference it attached, which `json.dumps` and `emit` leave out of the printed document."""

    __slots__ = ("reference",)
    reference: R

    def __init__(self, row: Mapping[str, object], reference: R, /) -> None:
        """Copies `row`, so one row passed to two builders carries each one's reference, and attaches `reference`."""
        super().__init__(row)
        self.reference = reference


def emit(document: Document, /) -> None:
    """Writes `document` as JSON to descriptor 0, the pipe the engine reads, leaving out each field a builder holds as `None` since its writer did not state it.

    The definition's own prints keep stdout. Where the engine names a descriptor in `ZIRBANA_WRITTEN`, the file and line each record of `document` was built at
    goes there first, by its path, beside the document and never inside it.
    """
    if (descriptor := os.environ.get("ZIRBANA_WRITTEN")) is not None:
        relative = cache(os.path.relpath)
        with open(int(descriptor), "w") as sites:
            json.dump([(path, relative(file), line) for path, file, line in _placed(document, ())], sites)
    with open(0, "w", closefd=False) as printed:
        json.dump(_stated(document), printed)


def written[V](value: V, /) -> V:
    """`value`, recorded where it is a record with the file and line of the call to the builder that returns it, two frames above this one."""
    if isinstance(value, dict):
        frame = sys._getframe(2)
        _written[id(value)] = (value, frame.f_code.co_filename, frame.f_lineno)
    return value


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


def _placed(value: object, path: tuple[str | int, ...], /) -> Iterator[tuple[tuple[str | int, ...], str, int]]:
    if (site := _written.get(id(value))) is not None and site[0] is value:
        yield (path, *site[1:])
    match value:
        case Mapping():
            for key, item in value.items():
                yield from _placed(item, (*path, key))
        case [*items]:
            for index, item in enumerate(items):
                yield from _placed(item, (*path, index))
        case _:
            pass


def _stated(value: object, /) -> object:
    match value:
        case Mapping():
            return frozendict((key, _stated(item)) for key, item in value.items() if item is not None)
        case [*items]:
            return tuple(_stated(item) for item in items)
        case _:
            return value
