import copy
import os
import traceback
from collections.abc import Callable, Iterator, Mapping, Sequence
from functools import reduce
from importlib import metadata
from typing import cast

__all__ = ["Declared", "Row", "among", "keyed", "named", "placed", "row", "stated", "thing", "version", "word", "written"]

version = metadata.version("zirbana")

_own = os.path.join(os.path.dirname(__file__), "")


class Row[R](dict[str, object]):

    __slots__ = ("reference",)
    reference: R

    def __init__(self, row: Mapping[str, object], reference: R, /) -> None:
        super().__init__(row)
        self.reference = reference


class _Written(dict[str, object]):

    __slots__ = ("site",)
    site: tuple[str, int]

    def __init__(self, record: Mapping[str, object], /) -> None:
        super().__init__(record)
        self.site = next((frame.f_code.co_filename, line) for frame, line in traceback.walk_stack(None) if not frame.f_code.co_filename.startswith(_own))


class Declared(_Written):

    __slots__ = ()


def written[V](value: V, kind: type[_Written] = _Written, /) -> V:
    return cast(V, kind(value)) if isinstance(value, dict) else value


def keyed[V](value: V, keys: Mapping[str, object] | None, paths: Sequence[Sequence[str | None]], /) -> V:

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
                copied = copy.copy(held) if isinstance(held, dict) else dict(held)
                copied[step] = at(held[step], rest)
                return copied
            case _:
                return held

    return cast(V, reduce(at, paths, value))


def placed(value: object, path: tuple[str | int, ...] = (), /) -> Iterator[tuple[tuple[str | int, ...], str, int]]:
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
    match value:
        case Mapping():
            return frozendict((key, stated(item)) for key, item in value.items() if item is not None)
        case [*items]:
            return tuple(stated(item) for item in items)
        case _:
            return value


type _Kind = tuple[str, str, tuple[str, ...]]


def _refused(builder: str, field: str, wanted: str, value: object, /) -> TypeError:
    return TypeError(f"{builder}(): `{field}` takes {wanted}, and was given {value!r}")


def _identity(value: object, kind: _Kind, /) -> str | None:
    word, field, tags = kind
    if not isinstance(value, _Written):
        return None
    held = next((value[tag] for tag in tags if tag in value), None) if tags else value
    found = held.get(field) if isinstance(held, Mapping) else None
    return found if isinstance(found, str) and found.startswith(f"{word}:") else None


def named(word: str, name: object, builder: str, /) -> str:
    if not isinstance(name, str):
        raise _refused(builder, "name", "text", name)
    return f"{word}:{name}"


def thing(value: object, kind: _Kind, builder: str, field: str, /) -> str:
    found = _identity(value, kind)
    if found is None:
        raise _refused(builder, field, f"a {kind[0]} a builder returned", value)
    return found


def row(value: object, builder: str, field: str, /) -> object:
    if not isinstance(value, Row):
        raise _refused(builder, field, "a row a builder returned", value)
    return cast(Row[object], value).reference


def among(value: object, kinds: Sequence[_Kind], rows: bool, words: Sequence[tuple[Callable[..., object], str]] = (), /) -> object:
    match value:
        case Row() if rows:
            return cast(Row[object], value).reference
        case [*items]:
            return [among(item, kinds, rows, words) for item in items]
        case _:
            found = next((found for kind in kinds if (found := _identity(value, kind)) is not None), None)
            return found if found is not None else next((said for taken, said in words if taken is value), value)


def word(value: object, words: Sequence[tuple[Callable[..., object], str]], builder: str, field: str, /) -> str:
    found = next((said for taken, said in words if taken is value), None)
    if found is None:
        raise _refused(builder, field, f"one of the builders {', '.join(str(getattr(taken, "__name__", taken)) for taken, _ in words)}, uncalled", value)
    return found
