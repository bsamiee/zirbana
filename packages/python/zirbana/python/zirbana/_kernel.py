from collections import Counter
from collections.abc import Callable, Mapping, Sequence
import copy
from dataclasses import dataclass
from functools import reduce
import os
from pathlib import Path, PurePath
import traceback
from typing import Any, cast, Protocol, TypeIs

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


class Row[R](_Written):
    __slots__ = ("reference",)
    reference: R

    def __init__(self, row: Mapping[str, object], reference: R, /) -> None:
        super().__init__(row)
        self.reference = reference

    @staticmethod
    def of[S](row: Mapping[str, object], reference: S, builder: str, field: str, /) -> Row[S]:
        match row:
            case Mapping():
                return Row(row, reference)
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


def attach[R](rows: Mapping[str, Mapping[str, object]], of: Callable[[str], R], builder: str, field: str, /) -> frozendict[str, Row[R]]:
    match rows:
        case Mapping():
            return frozendict((key, Row.of(row, of(key), builder, f"{field}.{key}")) for key, row in rows.items())
        case _:
            raise _refused(builder, field, "a map of rows", rows)


def project[Wire](values: Mapping[str, Wire | Row[Wire]], /) -> Mapping[str, Wire]:
    def attached(value: Wire | Row[Wire]) -> TypeIs[Row[Wire]]:
        return isinstance(value, Row)

    return frozendict((key, value.reference if attached(value) else value) for key, value in values.items())


def refer(value: object, accepted: Accepted, builder: str, field: str, /) -> object:
    match value:
        case [*items] if accepted.each is not None:
            return tuple(refer(item, accepted.each, builder, field) for item in items)
        case Row() if accepted.rows:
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


def stated(value: object, root: Path, /) -> tuple[object, list[_Site]]:
    active: set[int] = set()
    sites: list[_Site] = []

    def walk(node: object, path: tuple[object, ...]) -> object:
        match node:
            case _Written(site=(file, line)):
                sites.append((path, os.path.relpath(file, root), line))
        match node:
            case Mapping() | [*_]:
                identity = id(node)
                if identity in active:
                    raise ValueError(f"the value at `{''.join(f'[{step!r}]' for step in path)}` holds itself")
                active.add(identity)
                try:
                    return (
                        frozendict((key, walk(item, (*path, key))) for key, item in node.items())
                        if isinstance(node, Mapping)
                        else tuple(walk(item, (*path, index)) for index, item in enumerate(node))
                    )
                finally:
                    active.remove(identity)
            case _:
                return node

    return walk(value, ()), sites


# --- [EXPORTS] --------------------------------------------------------------------------

__all__ = ["Accepted", "Declared", "Row", "attach", "keyed", "named", "project", "refer", "stated", "written"]
