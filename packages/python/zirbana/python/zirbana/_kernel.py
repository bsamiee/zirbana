from collections import Counter
from collections.abc import Callable, Mapping, Sequence
import copy
from dataclasses import dataclass
from functools import reduce
from itertools import chain
import os
from pathlib import Path, PurePath
import traceback
from typing import Any, cast, Protocol

# --- [TYPES] ----------------------------------------------------------------------------

type _Site = tuple[tuple[object, ...], str, int]


class _Builder(Protocol):
    __name__: str

    def __call__(self, *args: Any, **kwargs: Any) -> object: ...


# --- [CONSTANTS] ------------------------------------------------------------------------

_OWN = PurePath(__file__).parent

# --- [MODELS] ---------------------------------------------------------------------------


class _Written(dict[str, object]):
    __slots__ = ("site",)
    site: tuple[str, int] | None

    def __init__(self, record: Mapping[Any, object], /) -> None:
        super().__init__(record)
        frames = ((frame.f_code.co_filename, line) for frame, line in traceback.walk_stack(None))
        self.site = next(((file, line) for file, line in frames if Path(file).is_absolute() and not PurePath(file).is_relative_to(_OWN)), None)


class Declared(_Written):
    __slots__ = ()


class _Row[R](_Written):
    __slots__ = ("reference",)
    reference: R

    def __init__(self, row: Mapping[str, object], reference: R, /) -> None:
        super().__init__(row)
        self.reference = reference

    @staticmethod
    def of[S](row: Mapping[str, object], reference: S, builder: str, field: str, /) -> _Row[S]:
        match row:
            case Mapping():
                return _Row(row, reference)
            case _:
                raise _refused(builder, field, "a row", row)


class _Word(str):
    __slots__ = ()


@dataclass(frozen=True, slots=True, kw_only=True)
class Accepted:
    kinds: tuple[str, ...] = ()
    rows: bool = False
    builders: tuple[tuple[_Builder, str], ...] = ()
    words: tuple[str, ...] = ()
    tags: tuple[str, ...] = ()
    each: Accepted | None = None

    @property
    def wanted(self) -> str:
        return _listed((
            *((f"{_listed(self.kinds)} as a builder returned it",) if self.kinds else ()),
            *(("a row as a builder returned it",) if self.rows else ()),
            *((f"{_listed(tuple(taken.__name__ for taken, _ in self.builders))} uncalled",) if self.builders else ()),
            *(f"`{word}`" for word in self.words),
            *(f"a record under `{tag}` as a builder returned it" for tag in self.tags),
            *((f"a list, each {self.each.wanted}",) if self.each is not None else ()),
        ))


# --- [OPERATIONS] -----------------------------------------------------------------------


def _refused(builder: str, field: str, wanted: str, value: object, /) -> TypeError:
    return TypeError(f"{builder}(): `{field}` takes {wanted}, and was given {value!r}")


def _listed(items: Sequence[str], /) -> str:
    match items:
        case [*rest, last] if rest:
            return f"{', '.join(rest)}{',' if len(rest) > 1 else ''} or {last}"
        case _:
            return "".join(items)


def written[V](value: V, kind: type[_Written] = _Written, /) -> V:
    match value:
        case dict():
            return cast("V", kind(value))
        case str():
            return cast("V", _Word(value))
        case _:
            return value


def named(word: str, name: object, builder: str, part: str, /) -> str:
    if not isinstance(name, str):
        raise _refused(builder, part, "text", name)
    return f"{word}:{name}"


def attach[R](rows: Mapping[str, Mapping[str, object]], of: Callable[[str], R], builder: str, field: str, /) -> frozendict[str, _Row[R]]:
    match rows:
        case Mapping():
            return frozendict((key, _Row.of(row, of(key), builder, f"{field}.{key}")) for key, row in rows.items())
        case _:
            raise _refused(builder, field, "a map of rows", rows)


def refer(value: object, accepted: Accepted, builder: str, field: str, /) -> object:
    match value:
        case [*items] if accepted.each is not None:
            return tuple(refer(item, accepted.each, builder, field) for item in items)
        case _Row() if accepted.rows:
            return value.reference
        case {"id": str(identity)} if isinstance(value, _Written) and any(identity.startswith(f"{kind}:") for kind in accepted.kinds):
            return identity
        case _ if (word := next((word for taken, word in accepted.builders if taken is value), None)) is not None:
            return word
        case str() if value in accepted.words:
            return value
        case _Written() if any(tag in value for tag in accepted.tags):
            return value
        case _:
            raise _refused(builder, field, accepted.wanted, value)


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
            case [str(step), *rest] if step in held:
                copied = copy.copy(held) if isinstance(held, _Written) else dict(held.items())
                copied[step] = at(copied[step], rest)
                return copied
            case _:
                return held

    return cast("V", reduce(at, paths, value))


def stated(value: object, path: tuple[object, ...] = (), above: frozenset[int] = frozenset(), /) -> tuple[object, tuple[_Site, ...]]:
    own = ((path, os.path.relpath(value.site[0]), value.site[1]),) if isinstance(value, _Written) and value.site is not None else ()
    match value:
        case Mapping() | [*_] if id(value) in above:
            raise ValueError(f"the value at `{''.join(f'[{step!r}]' for step in path)}` holds itself")
        case Mapping():
            held = tuple((key, *stated(item, (*path, key), above | {id(value)})) for key, item in value.items() if item is not None)
            return frozendict((key, document) for key, document, _ in held), (*own, *chain.from_iterable(sites for *_, sites in held))
        case [*items]:
            walked = tuple(stated(item, (*path, index), above | {id(value)}) for index, item in enumerate(items))
            return tuple(document for document, _ in walked), (*own, *chain.from_iterable(sites for _, sites in walked))
        case _:
            return value, own


# --- [EXPORTS] --------------------------------------------------------------------------

__all__ = ["Accepted", "Declared", "attach", "keyed", "named", "refer", "stated", "written"]
