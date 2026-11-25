"""The kernel of the declaring package, written by hand: the release every document states, what builders read, and what the runner writes of a definition's backend."""

import copy
import os
import traceback
from collections.abc import Callable, Iterator, Mapping, Sequence
from functools import reduce
from importlib import metadata
from typing import cast

__all__ = ["Declared", "Row", "among", "keyed", "named", "placed", "row", "stated", "thing", "version", "word", "written"]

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


def keyed[V](value: V, keys: Mapping[str, object] | None, paths: Sequence[Sequence[str | None]], /) -> V:
    """`value` copied so the value at the end of each path of steps, a key of a record or `None` for each value of a map, is the key of `keys` whose value is that same object, where one key alone holds it, and the value as passed otherwise, which the document refuses at its path."""

    def named(held: object) -> object:
        match [key for key, kept in (keys or {}).items() if kept is held]:
            case [only]:
                return only
            case _:
                return held

    def at(held: object, path: Sequence[str | None]) -> object:
        match path:
            case []:
                return named(held)
            case _ if not isinstance(held, Mapping):
                return held
            case [None, *rest]:
                return {key: at(item, rest) for key, item in held.items()}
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


type _Kind = tuple[str, str, tuple[str, ...]]
"""A kind of thing a field refers to: the word that opens its identity, the field that holds it, and the tags a vendor's builder holds that field under."""


def _refused(builder: str, field: str, wanted: str, value: object, /) -> TypeError:
    """A refusal of the value `field` of `builder` was given, which takes what `wanted` names."""
    return TypeError(f"{builder}(): `{field}` takes {wanted}, and was given {value!r}")


def _identity(value: object, kind: _Kind, /) -> str | None:
    """The identity of a thing of `kind` that a builder returned, which `value` holds under one of its tags, or in place where it holds none."""
    word, field, tags = kind
    if not isinstance(value, _Written):
        return None
    held = next((value[tag] for tag in tags if tag in value), None) if tags else value
    found = held.get(field) if isinstance(held, Mapping) else None
    return found if isinstance(found, str) and found.startswith(f"{word}:") else None


def named(word: str, name: object, builder: str, /) -> str:
    """The identity `<word>:<name>` of the thing `builder` makes of the name it was given: refused where that name is no text."""
    if not isinstance(name, str):
        raise _refused(builder, "name", "text", name)
    return f"{word}:{name}"


def thing(value: object, kind: _Kind, builder: str, field: str, /) -> str:
    """The identity of the thing of `kind` that `value`, the value `field` of `builder` was given, is: refused where no builder of that kind returned it."""
    found = _identity(value, kind)
    if found is None:
        raise _refused(builder, field, f"a {kind[0]} a builder returned", value)
    return found


def row(value: object, builder: str, field: str, /) -> object:
    """The reference a builder attached to `value`, the row `field` of `builder` was given: refused where no builder attached one."""
    if not isinstance(value, Row):
        raise _refused(builder, field, "a row a builder returned", value)
    return cast(Row[object], value).reference


def among(value: object, kinds: Sequence[_Kind], rows: bool, words: Sequence[tuple[Callable[..., object], str]] = (), /) -> object:
    """`value` as its document prints it: the reference attached to it where `rows` and it is a row, the identity of the thing it is where it is one of `kinds`, the word of the builder it is where it is one of `words`, passed uncalled, each item alike where it is a list, and itself otherwise, a value of the union printed whole."""
    match value:
        case Row() if rows:
            return cast(Row[object], value).reference
        case [*items]:
            return [among(item, kinds, rows, words) for item in items]
        case _:
            found = next((found for kind in kinds if (found := _identity(value, kind)) is not None), None)
            return found if found is not None else next((said for taken, said in words if taken is value), value)


def word(value: object, words: Sequence[tuple[Callable[..., object], str]], builder: str, field: str, /) -> str:
    """The word of the builder `value` is among `words`, the builders `field` of `builder` takes uncalled: refused where it is none of them."""
    found = next((said for taken, said in words if taken is value), None)
    if found is None:
        raise _refused(builder, field, f"one of the builders {', '.join(str(getattr(taken, "__name__", taken)) for taken, _ in words)}, uncalled", value)
    return found
