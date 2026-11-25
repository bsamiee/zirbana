"""The kernel of the declaring package, written by hand: the release every document states, what builders read, and what the runner writes of a definition's backend."""

import copy
import os
import traceback
from collections.abc import Iterator, Mapping, Sequence
from functools import reduce
from importlib import metadata
from typing import cast

__all__ = ["Declared", "Row", "keyed", "placed", "stated", "version", "written"]

version = metadata.version("zirbana")
"""Release of this package, which every document it writes states as its schema."""

_own = os.path.join(os.path.dirname(__file__), "")
"""Folder of this package's modules, whose frames stand between a writer's call and the builder it calls."""


class Row[R](dict[str, object]):
    """A row a builder returned with the reference it attached, which the document the runner writes leaves out."""

    __slots__ = ("reference",)
    reference: R

    def __init__(self, row: Mapping[str, object], reference: R, /) -> None:
        """Copies `row`, so one row passed to two builders carries each one's reference, and attaches `reference`."""
        super().__init__(row)
        self.reference = reference


class _Written(dict[str, object]):
    """A record a builder returned, holding the file and line of the writer's call that built it, which the document the runner writes leaves out."""

    __slots__ = ("site",)
    site: tuple[str, int]

    def __init__(self, record: Mapping[str, object], /) -> None:
        """Copies `record` with the file and line of the first frame on the stack outside this package: the writer's call to the builder that returns it."""
        super().__init__(record)
        self.site = next((frame.f_code.co_filename, line) for frame, line in traceback.walk_stack(None) if not frame.f_code.co_filename.startswith(_own))


class Declared(_Written):
    """A backend `backend(...)` returned, which the runner finds the one a definition holds among its module-level values by."""

    __slots__ = ()


def written[V](value: V, kind: type[_Written] = _Written, /) -> V:
    """`value` as a `kind` holding the file and line of the writer's call to the builder that returns it, where it is a record: a `Declared` from `backend(...)`."""
    return cast(V, kind(value)) if isinstance(value, dict) else value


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
                # A copy of a record a builder returned keeps its type and its site.
                copied = copy.copy(held) if isinstance(held, dict) else dict(held)
                copied[step] = at(held[step], rest)
                return copied
            case _:
                return held

    return cast(V, reduce(at, paths, value))


def placed(value: object, path: tuple[str | int, ...] = (), /) -> Iterator[tuple[tuple[str | int, ...], str, int]]:
    """Each record of `value` a builder returned, by its path of keys and indexes, with the file, relative to the working folder, and the line of the writer's call that built it."""
    if isinstance(value, _Written):
        yield (path, os.path.relpath(value.site[0]), value.site[1])
    match value:
        case Mapping():
            for key, item in value.items():
                yield from placed(item, (*path, key))
        case [*items]:
            for index, item in enumerate(items):
                yield from placed(item, (*path, index))
        case _:
            pass


def stated(value: object, /) -> object:
    """`value` as its document holds it, each field a builder holds as `None`, since its writer did not state it, left out."""
    match value:
        case Mapping():
            return frozendict((key, stated(item)) for key, item in value.items() if item is not None)
        case [*items]:
            return tuple(stated(item) for item in items)
        case _:
            return value
