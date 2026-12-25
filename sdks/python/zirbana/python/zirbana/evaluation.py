"""Evaluator the engine starts to run a Python definition and write the document it declares."""

import ast
from collections.abc import Iterator, Mapping, Sequence
from functools import cache, reduce
from itertools import filterfalse, takewhile
import json
from math import isfinite
import os
from pathlib import Path
import re
import sys
from types import CodeType, ModuleType, TracebackType
from typing import Any, get_args, NamedTuple, override
import warnings
from zirbana import App, Backend, Request
from zirbana._values import Call, Declaration, Owned, shown

# --- [TYPES] ----------------------------------------------------------------------------

type _Path = tuple[object, ...]
type _Site = tuple[str, int]
type _Written = Mapping[object, tuple[_Site, ast.expr]]


class _Place(NamedTuple):
    """Where a value stands in the document, the line that wrote it, what wrote its rows, and the values around it."""

    path: _Path
    site: _Site | None
    written: _Written
    above: tuple[object, ...]

    @override
    def __str__(self) -> str:
        """Path as the engine prints it."""
        return "".join(f"[{step}]" if isinstance(step, int) else f".{step}" for step in self.path).removeprefix(".")

    @property
    def declared(self) -> bool:
        """Whether a declaration is stated in full here, as the document itself or as an owned row."""
        match self.above:
            case () | (*_, Owned(), _):
                return True
            case _:
                return False

    def row(self, key: object, value: object, holder: object, /) -> _Place:
        """Return the place of a row in the value that stands here."""
        site, source = self.written.get(key, (self.site, None))
        return _Place((*self.path, key), site, dict(_written(site, source, value)), (*self.above, holder))


# --- [OPERATIONS] -----------------------------------------------------------------------

# --- [SOURCE]


@cache
def _parsed(file: str, /) -> ast.Module:
    try:
        with warnings.catch_warnings(action="ignore"):
            return ast.parse(Path(file).read_bytes())
    except OSError, SyntaxError:
        return ast.Module([], [])


@cache
def _calls(file: str, /) -> Mapping[tuple[int | None, int | None], ast.Call]:
    return {(node.end_lineno, node.end_col_offset): node for node in ast.walk(_parsed(file)) if isinstance(node, ast.Call)}


def _bindings(file: str, /) -> Iterator[tuple[int, str]]:
    """Yield each name a file binds by assignment or import, after its line."""
    for node in ast.walk(_parsed(file)):
        match node:
            case ast.Name(id=name, ctx=ast.Store()) | ast.alias(name=name, asname=None) | ast.alias(asname=str(name)):
                yield node.lineno, name
            case _:
                continue


@cache
def _positions(code: CodeType, /) -> Sequence[tuple[int | None, int | None, int | None, int | None]]:
    return tuple(code.co_positions())


def _unstarred(items: Sequence[ast.expr], /) -> Iterator[ast.expr]:
    return takewhile(lambda item: not isinstance(item, ast.Starred), items)


def _called(call: Call, root: Path | str, /) -> tuple[_Site, _Written] | None:
    """Return the line of a builder's call and what wrote each field, or None for code of no file."""
    path = call.code.co_filename
    line, end, _, column = _positions(call.code)[call.instruction // 2]
    if line is None or not Path(path).is_absolute():
        return None
    file = os.path.relpath(path, root)
    stated = _calls(path).get((end, column), ast.Call(ast.Constant(None), [], []))
    positional = zip(call.fields[: call.builder.co_argcount], _unstarred(stated.args))
    fields: dict[str | None, str] = dict(zip(call.builder.co_varnames, call.fields))
    named = ((fields[keyword.arg], keyword) for keyword in stated.keywords if keyword.arg in fields)
    return (file, line), {field: ((file, argument.lineno), argument) for field, argument in positional} | {field: ((file, keyword.lineno), keyword.value) for field, keyword in named}


def _written(site: _Site | None, source: ast.expr | None, value: object, /) -> Iterator[tuple[object, tuple[_Site, ast.expr]]]:
    """Yield what wrote each row of a value that a literal states."""
    file = site[0] if site else ""
    match source, value:
        case _, Owned(rows=rows):
            yield from _written(site, source, rows)
        case _, Declaration(_call=None, _record=record):
            yield from _written(site, source, record)
        case ast.Dict(keys=keys, values=values), Mapping():
            spread = max((place for place, key in enumerate(keys, 1) if key is None), default=0)
            held = tuple(value) if spread == 0 and len(value) == len(keys) else (None,) * len(keys)
            stated = tuple(zip(held, keys, values))[spread:]
            yield from ((key.value if isinstance(key, ast.Constant) else name, ((file, key.lineno), item)) for name, key, item in stated if key)
        case ((ast.List(elts=items) | ast.Tuple(elts=items)), Sequence()):
            yield from ((len(value) - place, ((file, item.lineno), item)) for place, item in enumerate(_unstarred(items[::-1]), 1))
            yield from ((place, ((file, item.lineno), item)) for place, item in enumerate(_unstarred(items)))
        case ast.Call(args=[], keywords=keywords), Mapping():
            yield from ((keyword.arg, ((file, keyword.lineno), keyword.value)) for keyword in keywords)
        case _:
            return


# --- [DOCUMENT]


def _keys(value: Declaration, above: Sequence[object], /) -> tuple[App, Sequence[str]] | None:
    """Return the app around a request, and the keys it declares the request under. Other values have none."""
    match [holder for holder in above if isinstance(holder, App)]:
        case [*_, App(_record=Mapping() as record) as app] if type(value) in get_args(Request.__value__):
            return app, [str(key) for key, row in getattr(record.get("resources"), "rows", {}).items() if row is value]
        case _:
            return None


def serialize(declaration: Declaration, /, root: Path | str = os.curdir) -> tuple[object, Mapping[_Path, _Site]]:
    """Return the document of a declaration and the lines that wrote it.

    Args:
        declaration: What a builder returned.
        root: Folder the names of source files are relative to.

    Returns:
        Values JSON can hold, then a file and line by path. A path without one was written at the line of the nearest path above it.

    Raises:
        ExceptionGroup: If JSON cannot hold some values, with a `ValueError` for each.
    """
    sites: dict[_Path, _Site] = {}
    refusals: list[ValueError] = []

    def refused(held: str, place: _Place) -> None:
        line = place.site and "{}:{}: ".format(*place.site)
        refusals.append(ValueError(f"{line or ''}the value at `{place}` holds {held}"))

    def rows(holder: object, held: Mapping[Any, object], place: _Place) -> dict[object, object]:
        sites.update({(*place.path, key): place.written[key][0] for key in held if key in place.written})
        return {key: walk(value, place.row(key, value, holder)) for key, value in held.items()}

    def walk(value: object, place: _Place) -> object:
        match value:
            case _ if any(value is holder for holder in place.above):
                return refused("itself", place)
            case Declaration(_reference=str(reference)) if not place.declared:
                return reference
            case Declaration() if not place.declared and (owner := _keys(value, place.above)):
                match owner:
                    case _, [key]:
                        return key
                    case holder, []:
                        return refused(f"{value!r}, which {holder!r} declares under no key", place)
                    case holder, keys:
                        return refused(f"{value!r}, which {holder!r} declares as {' and '.join(keys)}. State one of these keys", place)
            case Declaration(_record=record, _tag=tag, _call=call):
                called = _called(call, root) if call else None
                sites.update({place.path: called[0]} if called else {})
                site, written = called or (place.site, place.written)
                body = walk(record, _Place((*place.path, *([] if tag is None else [tag])), site, written, (*place.above, value)))
                return body if tag is None else {tag: body}
            case Owned(rows=held):
                return walk(held, place._replace(above=(*place.above, value)))
            case None | int():
                return value
            case float() if isfinite(value):
                return value
            case str() if not re.search(r"[\ud800-\udfff]", value):
                return value
            case str():
                return refused(f"{value!r}, which is no Unicode text", place)
            case Mapping():
                for key in filterfalse(lambda key: isinstance(key, str), value):
                    refused(f"{shown(key)} as a key", place._replace(site=place.row(key, None, value).site))
                return rows(value, value, place)
            case Sequence() if not isinstance(value, bytes | bytearray | memoryview):
                return list(rows(value, dict(enumerate(value)), place).values())
            case _:
                return refused(shown(value), place)

    document = walk(declaration, _Place((), None, {}, ()))
    if refusals:
        raise ExceptionGroup("JSON cannot hold this declaration", refusals)
    return document, sites


# --- [FAILURE]


def _links(trace: TracebackType | None, /) -> Iterator[TracebackType]:
    while trace:
        yield trace
        trace = trace.tb_next


def _trimmed(trace: TracebackType | None, /) -> TracebackType | None:
    """Return a traceback without the frames of this package."""
    kept = [link for link in _links(trace) if link.tb_frame.f_globals.get("__package__") != __package__]
    return reduce(lambda below, link: TracebackType(below, link.tb_frame, link.tb_lasti, link.tb_lineno), reversed(kept), None)


def _related(error: BaseException, /) -> Sequence[BaseException]:
    """Return an error and every other that its traceback prints."""
    found, pending = list[BaseException](), [error]
    while pending:
        found.append(each := pending.pop())
        within = each.exceptions if isinstance(each, BaseExceptionGroup) else ()
        pending.extend(other for other in (each.__cause__, each.__context__, *within) if other is not None and other not in found and other not in pending)
    return found


# --- [ENTRY_POINTS] ---------------------------------------------------------------------

if __name__ == "__main__":
    match sys.argv[1:]:
        case [folder, named]:
            output, file, root = Path(folder).absolute(), os.path.abspath(named), Path.cwd()
        case _:
            sys.exit("the evaluator takes the folder it writes to and the definition it runs")
    sys.dont_write_bytecode = True
    name, export = Path(file).stem, "project"
    module = sys.modules[name] = ModuleType(name)
    module.__file__ = file
    try:
        exec(compile(Path(file).read_bytes(), file, "exec"), vars(module))
        project = getattr(module, export) if export in vars(module) else None
    except BaseException as error:
        for related in _related(error):
            related.__traceback__ = _trimmed(related.__traceback__)
        report, trace = sys.excepthook, error.__traceback__
        sys.excepthook = lambda kind, error, _: report(kind, error.with_traceback(trace), trace)
        raise
    finally:
        sys.stdout.flush()
    if not isinstance(project, Backend):
        lines = [line for line, bound in _bindings(file) if bound == export]
        sys.exit(f"`{named}` must export `{export}` as a value returned by `backend(...)`" + (f", and {named}:{max(lines)} holds {shown(project)}" if lines else ""))
    try:
        document, sites = serialize(project, root)
    except ExceptionGroup as refused:
        sys.exit("\n".join(f"`{named}` declares a backend JSON cannot hold: {refusal}" for refusal in refused.exceptions))
    for written, content in {"document.json": document, "positions.json": [(path, *site) for path, site in sites.items()]}.items():
        with (output / written).open("x", encoding="utf-8") as stream:
            stream.write(json.dumps(content))

# --- [EXPORTS] --------------------------------------------------------------------------

__all__ = ["serialize"]
