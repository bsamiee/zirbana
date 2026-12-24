"""Values the generated builders return, and the document they serialize into."""

from collections import defaultdict
from collections.abc import Mapping, Sequence
from itertools import starmap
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


def _composed(builder: str, fields: Mapping[str, str | Sequence[str]], declarations: Sequence[object], /) -> dict[str, object]:
    groups = defaultdict[str, list[Written]](list)
    for declaration in declarations:
        match declaration:
            case Written(kind=kind) if kind in fields:
                groups[kind].append(declaration)
            case _:
                raise TypeError(f"{builder}() takes {_listed(tuple(fields))} as its builder returns it, and was given {declaration!r}")

    def placed(kind: str, rows: list[Written]) -> tuple[str, object]:
        match fields[kind], rows:
            case [str(field)], _:
                return field, rows
            case str(field), [row]:
                return field, row
            case _:
                raise TypeError(f"{builder}() takes one {kind}")

    return dict(starmap(placed, groups.items()))


def _sole(value: object, child: Mapping[str, str], /) -> object:
    match value:
        case Written(kind=held) if held == child["builder"]:
            match value.get(child["field"]):
                case Mapping() as rows if len(rows) > 1:
                    raise TypeError(f"{value.reference} has several {child['field']}. Choose {_listed(tuple(map(str, rows)))}")
                case Mapping() as rows if rows:
                    return next(iter(rows.values()))
                case _:
                    return f"{value.reference}/{child['kind']}:{child['implied']}"
        case _:
            return value


def _linked(row: object, link: Mapping[str, Any], /) -> object:
    match _sole(row, link["child"]):
        case Written(kind=held) as target if held != link["child"]["row"]:
            return target
        case str() | Written() as target:
            return Written(link["shape"], {link["tag"]: target})
        case target:
            return target


def _converted(value: Any, conversion: Mapping[str, Any], parent: str | None, /) -> object:
    match conversion:
        case {"children": child}:
            return {key: Written(child["row"], row, reference=f"{parent}/{child['kind']}:{key}") for key, row in value.items()}
        case {"linked": link}:
            return {key: _linked(row, link) for key, row in value.items()}
        case {"sole": child}:
            return _sole(value, child)
        case _:
            tag, dropped = conversion["copied"].values()
            return {key: item for key, item in value[tag].items() if key not in dropped}


def build(call: Mapping[str, Any], given: Mapping[str, object], declarations: Sequence[object] = (), /) -> object:
    """Return the record of a builder call without the options it left out."""
    fields, changes = call.get("declarations", {}), call.get("converted", {})
    record = {**_composed(call["builder"], fields, declarations), **{key: value for key, value in given.items() if value is not None}, **call.get("constants", {})}
    match call:
        case {"identity": [field, kind]}:
            record[field] = identity = f"{kind}:{record[field]}"
            reference = None if "tag" in call else identity
        case {"shared": [field, kind]} if field in record:
            identity = reference = f"{kind}:{record[field]}"
        case _:
            identity = reference = None
    record |= {field: _converted(record[field], change, identity) for field, change in changes.items() if field in record}
    lists = [field[0] for field in fields.values() if not isinstance(field, str)]
    maps = [field for field, change in changes.items() if "children" in change or "linked" in change]
    return Written(call["kind"], {call["tag"]: record} if "tag" in call else record, reference=reference, collections=lists + maps)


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

__all__ = ["Written", "build", "serialize"]
