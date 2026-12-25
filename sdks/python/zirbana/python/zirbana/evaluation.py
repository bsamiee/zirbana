"""Evaluator the engine starts to run a Python definition and write the document it declares."""

import ast
from collections.abc import Iterator, Mapping, Sequence
from functools import cache, partial, reduce
from io import open_code, TextIOWrapper
from itertools import filterfalse, takewhile
import json
import os
import re
import sys
from types import CodeType, ModuleType, TracebackType
lazy import dis
lazy from math import isfinite
lazy from typing import Any
lazy import warnings
from zirbana import App, Backend, Postgres
from zirbana._values import Declaration, Owned, shown

# --- [TYPES] ----------------------------------------------------------------------------

type _Path = tuple[object, ...]
type _Site = tuple[str, int]
type _Stated = tuple[object, int, ast.expr]

# --- [OPERATIONS] -----------------------------------------------------------------------

# --- [SOURCE]


@cache
def _parsed(file: str, /) -> Any:
    with open_code(file) as source:
        return compile(source.read(), file, "exec", ast.PyCF_ONLY_AST)


@cache
def _calls(file: str, /) -> Mapping[tuple[int | None, int | None], ast.Call]:
    """Return the calls of a file by the position each one ends at, or none for a file that is gone."""
    try:
        with warnings.catch_warnings(action="ignore"):
            tree = _parsed(file)
    except OSError, SyntaxError:
        tree = ast.Module([], [])
    return {(node.end_lineno, node.end_col_offset): node for node in ast.walk(tree) if isinstance(node, ast.Call)}


def _arguments(call: ast.Call, builder: CodeType, fields: Sequence[str], /) -> Iterator[_Stated]:
    """Yield the field, line and expression of each argument. A `partial` of a builder places its positional arguments elsewhere."""
    match call.func:
        case ast.Name(id=name) | ast.Attribute(attr=name) if name == builder.co_name:
            positional = takewhile(lambda argument: not isinstance(argument, ast.Starred), call.args)
        case _:
            positional = ()
    named: Mapping[str | None, str] = dict(zip(builder.co_varnames, fields))
    yield from ((field, argument.lineno, argument) for field, argument in zip(fields[: builder.co_argcount], positional))
    yield from ((named[keyword.arg], keyword.lineno, keyword.value) for keyword in call.keywords if keyword.arg in named)


def _rows(literal: ast.expr | None, held: object, /) -> Iterator[_Stated]:
    """Yield the key, line and expression of each row a literal states and no unpacked value can replace."""
    match literal, held:
        case ast.Dict(keys=keys, values=values), Mapping():
            unpacked = max((place for place, key in enumerate(keys, 1) if key is None), default=0)
            names = tuple(held) if unpacked == 0 and len(held) == len(keys) else (None,) * len(keys)
            stated = tuple(zip(names, keys, values))[unpacked:]
            yield from ((key.value if isinstance(key, ast.Constant) else name, key.lineno, value) for name, key, value in stated if key)
        case ast.List(elts=items) | ast.Tuple(elts=items), Sequence():
            unpacked = [place for place, item in enumerate(items) if isinstance(item, ast.Starred)] or [len(items)]
            yield from ((place, item.lineno, item) for place, item in enumerate(items[: unpacked[0]]))
            yield from ((place, item.lineno, item) for place, item in enumerate(items[unpacked[-1] + 1 :], len(held) - len(items) + unpacked[-1] + 1))
        case ast.Call(args=[], keywords=keywords), Mapping():
            yield from ((keyword.arg, keyword.lineno, keyword.value) for keyword in keywords)
        case _:
            return


# --- [DOCUMENT]


def _is_text(value: object, /) -> bool:
    return isinstance(value, str) and (value.isascii() or not re.search(r"[\ud800-\udfff]", value))


def _keys(app: App, request: Declaration, /) -> Sequence[str]:
    """Return the keys an app declares a request under."""
    match app:
        case App(_record={"resources": Owned(rows=Mapping() as resources)}):
            return [str(key) for key, row in resources.items() if row is request]
        case _:
            return ()


def serialize(declaration: Declaration, /, root: str | os.PathLike[str] = os.curdir) -> tuple[object, Mapping[_Path, _Site]]:
    """Return the document of a declaration and the lines that wrote it.

    Args:
        declaration: What a builder returned.
        root: Folder the names of source files are relative to.

    Returns:
        Values JSON can hold, then a file and line by path. A path without one was written at the line of the nearest path above it.

    Raises:
        ExceptionGroup: If JSON cannot hold some values, with a `ValueError` for each.
    """
    relative = cache(partial(os.path.relpath, start=root))
    positions: dict[int, Sequence[tuple[int | None, int | None, int | None, int | None]]] = {}
    sites: dict[_Path, _Site] = {}
    refusals: list[ValueError] = []

    def refused(held: str, path: _Path, site: _Site | None) -> None:
        place = "".join(f"[{step}]" if isinstance(step, int) else f".{step}" for step in path).removeprefix(".")
        refusals.append(ValueError(f"{'{}:{}: '.format(*site) if site else ''}the value at `{place}` holds {held}"))

    def rows(held: Mapping[Any, object] | Sequence[object], path: _Path, site: _Site | None, stated: Iterator[_Stated], above: tuple[object, ...]) -> object:
        items = dict(held if isinstance(held, Mapping) else enumerate(held))
        written = {key: ((site[0], line), source) for key, line, source in stated if site and key in items}
        sites.update({(*path, key): place for key, (place, _) in written.items()})
        for key in filterfalse(_is_text, items) if isinstance(held, Mapping) else ():
            refused(f"{shown(key)} as a key", path, written.get(key, (site,))[0])
        body = {key: walk(item, (*path, key), *written.get(key, (site, None)), above) for key, item in items.items()}
        return body if isinstance(held, Mapping) else list(body.values())

    def walk(value: object, path: _Path, site: _Site | None, source: ast.expr | None, above: tuple[object, ...]) -> object:
        is_reference = above and not isinstance(above[-1], Owned)
        match value:
            case None | int():
                return value
            case str() if _is_text(value):
                return value
            case str():
                return refused(f"{value!r}, which is no Unicode text", path, site)
            case float() if isfinite(value):
                return value
            case Declaration(_reference=str(reference)) if is_reference:
                return reference
            case Postgres() if is_reference and (app := next((holder for holder in above if isinstance(holder, App)), None)):
                keys = _keys(app, value)
                declared = f"as {' and '.join(keys)}. State one of these keys" if keys else "under no key"
                return keys[0] if len(keys) == 1 else refused(f"{value!r}, which {app!r} declares {declared}", path, site)
            case Declaration(_call=None, _record=record):
                return walk(record, path, site, source, (*above, value))
            case Declaration(_call=(code, instruction, builder, fields), _record=Mapping() as record, _tag=tag):
                line, end, _, column = (positions.get(id(code)) or positions.setdefault(id(code), tuple(code.co_positions())))[instruction // 2]
                call = None
                if line is not None and os.path.isabs(code.co_filename):
                    call = _calls(code.co_filename).get((end, column))
                    sites[path] = site = relative(code.co_filename), line
                stated = _arguments(call, builder, fields) if call else iter(())
                body = rows(record, path if tag is None else (*path, tag), site, stated, (*above, value))
                return body if tag is None else {tag: body}
            case Owned(rows=held):
                return rows(held, path, site, _rows(source, held), (*above, value))
            case Mapping() | Sequence() if any(value is holder for holder in above):
                return refused("itself", path, site)
            case Mapping() | Sequence() if not isinstance(value, bytes | bytearray | memoryview):
                return rows(value, path, site, _rows(source, value), (*above, value))
            case _:
                return refused(shown(value), path, site)

    document = walk(declaration, (), None, None, ())
    if refusals:
        raise ExceptionGroup("JSON cannot hold this declaration", refusals)
    return document, sites


# --- [FAILURE]


def _trim(error: BaseException, /) -> None:
    """Take the frames of this package out of every traceback an error prints."""
    found, pending = list[BaseException](), [error]
    while pending:
        found.append(each := pending.pop())
        links, trace = list[TracebackType](), each.__traceback__
        while trace:
            links.append(trace)
            trace = trace.tb_next
        kept = [link for link in links if link.tb_frame.f_globals.get("__package__") != __package__]
        each.__traceback__ = reduce(lambda below, link: TracebackType(below, link.tb_frame, link.tb_lasti, link.tb_lineno), reversed(kept), None)
        within = each.exceptions if isinstance(each, BaseExceptionGroup) else ()
        pending += [other for other in (each.__cause__, each.__context__, *within) if other is not None and other not in found]


# --- [ENTRY_POINTS] ---------------------------------------------------------------------

if __name__ == "__main__":
    folder, named = sys.argv[1:]
    output, file, root = os.path.abspath(folder), os.path.abspath(named), os.path.abspath(os.curdir)
    if isinstance(sys.stdout, TextIOWrapper):
        sys.stdout.reconfigure(line_buffering=True)
    sys.dont_write_bytecode = True
    module = ModuleType(named.removesuffix(".py"))
    sys.modules[module.__name__] = module
    module.__file__ = file
    try:
        code = compile(_parsed(file), file, "exec")
        exec(code, vars(module))
        project = module.project if "project" in vars(module) else None
    except BaseException as error:
        _trim(error)
        report, trace = sys.excepthook, error.__traceback__
        sys.excepthook = lambda kind, error, _: report(kind, error.with_traceback(trace), trace)
        raise
    if not isinstance(project, Backend):
        lines = [step.line_number for step in dis.get_instructions(code) if (step.opname, step.argval) == ("STORE_NAME", "project")]
        sys.exit(f"`{named}` must export `project` as a value returned by `backend(...)`" + (f", and {named}:{lines[-1]} holds {shown(project)}" if lines else ""))
    try:
        document, sites = serialize(project, root)
    except ExceptionGroup as refused:
        sys.exit("\n".join(f"`{named}` declares a backend JSON cannot hold: {refusal}" for refusal in refused.exceptions))
    for written, content in {"document.json": document, "positions.json": [(path, *site) for path, site in sites.items()]}.items():
        with open(os.path.join(output, written), "x", encoding="utf-8") as stream:
            stream.write(json.dumps(content))

# --- [EXPORTS] --------------------------------------------------------------------------

__all__ = ["serialize"]
