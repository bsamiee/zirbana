import copy
import os
import traceback
from collections import Counter
from collections.abc import Callable, Mapping, Sequence
from functools import reduce
from itertools import chain
from pathlib import PurePath
from typing import cast
from zirbana._generated._version import version

# --- [TYPES] ----------------------------------------------------------------------------

type _Kind = tuple[str, str, tuple[str, ...]]
type _Words = Sequence[tuple[Callable[..., object], str]]

# --- [CONSTANTS] ------------------------------------------------------------------------

_OWN = PurePath(__file__).parent

# --- [MODELS] ---------------------------------------------------------------------------


class _Written(dict[str, object]):
    __slots__ = ("site",)
    site: tuple[str, int] | None

    def __init__(self, record: Mapping[str, object], /) -> None:
        super().__init__(record)
        frames = ((frame.f_code.co_filename, line) for frame, line in traceback.walk_stack(None))
        self.site = next(((file, line) for file, line in frames if os.path.isabs(file) and not PurePath(file).is_relative_to(_OWN)), None)


class Declared(_Written):
    __slots__ = ()


class Row[R](_Written):
    __slots__ = ("reference",)
    reference: R

    def __init__(self, row: Mapping[str, object], reference: R, /) -> None:
        super().__init__(row)
        self.reference = reference


class _Word(str):
    __slots__ = ()


# --- [OPERATIONS] -----------------------------------------------------------------------


def written[V](value: V, kind: type[_Written] = _Written, /) -> V:
    match value:
        case dict():
            return cast(V, kind(value))
        case str():
            return cast(V, _Word(value))
        case _:
            return value


def keyed[V](value: V, keys: Mapping[str, object] | None, paths: Sequence[Sequence[str | None]], /) -> V:
    owned = tuple((id(kept), key) for key, kept in (keys or {}).items() if isinstance(kept, _Written | _Word))
    counted = Counter(holder for holder, _ in owned)
    key_of = {holder: key for holder, key in owned if counted[holder] == 1}

    def at(held: object, path: Sequence[str | None]) -> object:
        match path:
            case []:
                return key_of.get(id(held), held)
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


def stated(value: object, /) -> tuple[object, tuple[tuple[tuple[str | int, ...], str, int], ...]]:
    sites: list[tuple[tuple[str | int, ...], str, int]] = []

    def walked(held: object, path: tuple[str | int, ...], above: frozenset[int]) -> object:
        if isinstance(held, _Written) and held.site is not None:
            sites.append((path, os.path.relpath(held.site[0]), held.site[1]))
        match held:
            case Mapping() | [*_] if id(held) in above:
                raise ValueError(f"the value at `{''.join(f'[{step!r}]' for step in path)}` holds itself")
            case Mapping():
                holding = above | {id(held)}
                return frozendict((key, walked(item, (*path, key), holding)) for key, item in held.items() if item is not None)
            case [*items]:
                holding = above | {id(held)}
                return tuple(walked(item, (*path, index), holding) for index, item in enumerate(items))
            case _:
                return held

    return walked(value, (), frozenset()), tuple(sites)


def _refused(builder: str, field: str, wanted: str, value: object, /) -> TypeError:
    return TypeError(f"{builder}(): `{field}` takes {wanted}, and was given {value!r}")


def _listed(items: Sequence[str], /) -> str:
    match items:
        case [*rest, last] if rest:
            return f"{', '.join(rest)}{',' if len(rest) > 1 else ''} or {last}"
        case _:
            return "".join(items)


def _uncalled(words: _Words, /) -> str:
    return f"{_listed([str(getattr(taken, '__name__', taken)) for taken, _ in words])} uncalled"


def _identity(value: object, kind: _Kind, /) -> str | None:
    word, field, tags = kind
    if not isinstance(value, _Written):
        return None
    held = next((value[tag] for tag in tags if tag in value), None) if tags else value
    found = held.get(field) if isinstance(held, Mapping) else None
    return found if isinstance(found, str) and found.startswith(f"{word}:") else None


def named(word: str, name: object, builder: str, part: str, /) -> str:
    if not isinstance(name, str):
        raise _refused(builder, part, "text", name)
    return f"{word}:{name}"


def thing(value: object, kind: _Kind, builder: str, field: str, /) -> str:
    found = _identity(value, kind)
    if found is None:
        raise _refused(builder, field, f"{kind[0]} as a builder returned it", value)
    return found


def row(value: object, builder: str, field: str, /) -> object:
    if not isinstance(value, Row):
        raise _refused(builder, field, "a row as a builder returned it", value)
    return cast(Row[object], value).reference


def among(value: object, kinds: Sequence[_Kind], rows: bool, words: _Words, said: Sequence[str], tags: Sequence[str], listed: bool, builder: str, field: str, /) -> object:
    identities = (found for kind in kinds if (found := _identity(value, kind)) is not None)
    uncalled = (spoken for taken, spoken in words if taken is value)
    match value:
        case Row() if rows:
            return cast(Row[object], value).reference
        case [*items] if listed:
            return [among(item, kinds, rows, words, said, tags, False, builder, field) for item in items]
        case _ if (found := next(chain(identities, uncalled), None)) is not None:
            return found
        case str() if value in said:
            return value
        case Mapping() if len(value) == 1 and next(iter(value)) in tags:
            return value
        case _:
            things = tuple(dict.fromkeys(kind[0] for kind in kinds))
            wanted = (
                *((f"{_listed(things)} as a builder returned it",) if things else ()),
                *(("a row as a builder returned it",) if rows else ()),
                *((_uncalled(words),) if words else ()),
                *(f"`{spoken}`" for spoken in said),
                *(f"a record under `{tag}` as a builder returned it" for tag in tags),
            )
            alone = _listed(wanted)
            raise _refused(builder, field, _listed((*wanted, f"a list, each {alone}")) if listed else alone, value)


def word(value: object, words: _Words, builder: str, field: str, /) -> str:
    found = next((said for taken, said in words if taken is value), None)
    if found is None:
        raise _refused(builder, field, _uncalled(words), value)
    return found


# --- [EXPORTS] --------------------------------------------------------------------------

__all__ = ["Declared", "Row", "among", "keyed", "named", "row", "stated", "thing", "version", "word", "written"]
