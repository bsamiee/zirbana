"""Values the generated builders return, and the document they serialize into."""

from collections import defaultdict
from collections.abc import Mapping, Sequence
import os
from pathlib import Path, PurePath
import traceback
from typing import Any

# --- [VALUES] ---------------------------------------------------------------------------

_OWN = PurePath(__file__).parent

# --- [TYPES] ----------------------------------------------------------------------------

type _Position = tuple[tuple[object, ...], str, int]


class Written(dict[str, object]):
    """Record a builder returned, its declaration line, and the reference it prints outside its collection."""

    __slots__ = ("collections", "kind", "reference", "site")

    def __init__(self, kind: str, record: Mapping[Any, object], /, *, reference: str | None = None, collections: Sequence[str] = ()) -> None:
        """Copy the record and find the line that wrote it."""
        super().__init__(record)
        self.kind = kind
        self.reference = reference
        self.collections = collections
        frames = ((frame.f_code.co_filename, line) for frame, line in traceback.walk_stack(None))
        self.site = next(((file, line) for file, line in frames if Path(file).is_absolute() and not PurePath(file).is_relative_to(_OWN)), None)


# --- [OPERATIONS] -----------------------------------------------------------------------


def _listed(items: Sequence[str], /) -> str:
    match items:
        case [*rest, last] if rest:
            return f"{', '.join(rest)}{',' if len(rest) > 1 else ''} or {last}"
        case _:
            return "".join(items)


def written(kind: str, record: Mapping[str, object], /, *, tag: str | None = None, reference: str | None = None, collections: Sequence[str] = ()) -> object:
    """Return the record of a builder call without the options it left out."""
    stated = {key: value for key, value in record.items() if value is not None}
    return Written(kind, stated if tag is None else {tag: stated}, reference=reference, collections=collections)


def compose(builder: str, declarations: Sequence[object], lists: Mapping[str, str], singles: Mapping[str, str], /) -> dict[str, object]:
    """Group declarations under the field that holds their kind."""
    fields = {**lists, **singles}
    groups = defaultdict[str, list[Written]](list)
    for declaration in declarations:
        match declaration:
            case Written(kind=kind) if kind in fields:
                groups[kind].append(declaration)
            case _:
                raise TypeError(f"{builder}() takes {_listed(tuple(fields))} as its builder returns it, and was given {declaration!r}")
    if (repeated := next((kind for kind in singles if len(groups[kind]) > 1), None)) is not None:
        raise TypeError(f"{builder}() takes one {repeated}")
    return {fields[kind]: rows[0] if kind in singles else rows for kind, rows in groups.items() if rows}


def children[Handle: Written](parent: str, kind: str, handle: type[Handle], shape: str, rows: Mapping[str, Mapping[str, object]] | None, /) -> dict[str, Handle] | None:
    """Give each named row the address other builders reference it by."""
    return None if rows is None else {key: handle(shape, row, reference=f"{parent}/{kind}:{key}") for key, row in rows.items()}


def sole(value: object, kind: str, field: str, implied: str, /) -> object:
    """Resolve a declaration to its only child, or return any other value unchanged."""
    match value:
        case Written(kind=held) if held == kind:
            match value.get(field):
                case Mapping() as rows if len(rows) > 1:
                    raise TypeError(f"{value.reference} has several {field}. Choose {_listed(tuple(map(str, rows)))}")
                case Mapping() as rows if rows:
                    return next(iter(rows.values()))
                case _:
                    return f"{value.reference}/{implied}"
        case _:
            return value


def linked(rows: Mapping[str, object] | None, tag: str, shape: str, child: str, parent: tuple[str, str, str], /) -> dict[str, object] | None:
    """Write a request for each row that references another declaration's child."""

    def link(row: object) -> object:
        match sole(row, *parent):
            case str() as target:
                return written(shape, {tag: target})
            case Written(kind=held) as target if held == child:
                return written(shape, {tag: target})
            case target:
                return target

    return None if rows is None else {key: link(row) for key, row in rows.items()}


def without(value: Mapping[str, object], field: str, /) -> dict[str, object]:
    """Copy a record without one field."""
    return {key: item for key, item in value.items() if key != field}


def _printed(value: Written, above: Sequence[Written], /) -> tuple[object, str | None]:
    if value.reference is not None:
        return value.reference, None
    collected = (record.get(name) for record in reversed(above) for name in record.collections)
    declared = next((rows for rows in collected if isinstance(rows, Mapping) and any(isinstance(row, Written) and row.kind == value.kind for row in rows.values())), None)
    match None if declared is None else [str(key) for key, row in declared.items() if row is value]:
        case None:
            return value, None
        case [key]:
            return key, None
        case []:
            return value, "a request its app declares under no key"
        case keys:
            return value, f"a request its app declares as {' and '.join(keys)}. State one of these keys"


def serialize(value: Written, root: Path, /) -> tuple[object, list[_Position]]:
    """Return the JSON document of a value and the written line of each record in it."""
    active: set[int] = set()
    sites: list[_Position] = []

    def walk(node: object, path: tuple[object, ...], above: tuple[Written, ...], *, collection: bool = False, member: bool = False) -> object:
        printed, refusal = _printed(node, above) if isinstance(node, Written) and not member else (node, None)
        if printed is not node or not isinstance(node, (Mapping, Sequence)) or isinstance(node, (str, bytes)):
            return printed
        if (held := "itself" if id(node) in active else refusal) is not None:
            raise ValueError(f"the value at `{''.join(f'[{step!r}]' for step in path)}` holds {held}")
        if isinstance(node, Written) and node.site is not None:
            file, line = node.site
            sites.append((path, os.path.relpath(file, root), line))
        within, collections = ((*above, node), node.collections) if isinstance(node, Written) else (above, ())
        active.add(id(node))
        try:
            match node:
                case Mapping():
                    return {key: walk(item, (*path, key), within, collection=key in collections, member=collection) for key, item in node.items()}
                case _:
                    return [walk(item, (*path, index), within, member=collection) for index, item in enumerate(node)]
        finally:
            active.remove(id(node))

    return walk(value, (), (), member=True), sites


# --- [EXPORTS] --------------------------------------------------------------------------

__all__ = ["Written", "children", "compose", "linked", "serialize", "sole", "without", "written"]
