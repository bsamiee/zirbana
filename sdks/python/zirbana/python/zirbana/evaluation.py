"""Evaluator the engine starts to run a Python definition and write the document it declares."""

import ast
from collections.abc import Mapping, Sequence
from functools import cache
from io import open_code
from itertools import filterfalse, takewhile
import json
import linecache
import os
import sys
from types import FunctionType, ModuleType
lazy from math import isfinite
lazy from typing import Any
from zirbana import App, Backend, Postgres
from zirbana._values import Declaration, Owned

# --- [TYPES] ----------------------------------------------------------------------------

type _Path = tuple[object, ...]
type _Site = tuple[str, int]
type _Stated = Mapping[object, tuple[int, ast.expr]]

# --- [OPERATIONS] -----------------------------------------------------------------------


@cache
def _source(file: str, /) -> tuple[str, Mapping[tuple[int | None, int | None], ast.Call]]:
    """Return the relative name of a file, and its calls by the position each one ends at."""
    tree = ast.parse("".join(linecache.getlines(file)), file)
    return os.path.relpath(file), {(node.end_lineno, node.end_col_offset): node for node in ast.walk(tree) if isinstance(node, ast.Call)}


def _stated(source: ast.expr | None, positional: Sequence[str] = (), names: Mapping[str | None, str] = frozendict(), /) -> _Stated:
    """Return the line and expression of each argument, key or item that an expression states."""
    match source:
        case ast.Call(args=arguments, keywords=keywords):
            named = {names.get(keyword.arg, keyword.arg): (keyword.lineno, keyword.value) for keyword in keywords}
            return {field: (argument.lineno, argument) for field, argument in zip(positional, arguments)} | named
        case ast.Dict(keys=keys, values=values):
            return {key.value: (key.lineno, value) for key, value in zip(keys, values) if isinstance(key, ast.Constant)}
        case ast.List(elts=items) | ast.Tuple(elts=items):
            return {place: (item.lineno, item) for place, item in enumerate(takewhile(lambda item: not isinstance(item, ast.Starred), items))}
        case _:
            return dict[object, tuple[int, ast.expr]]()


def _is_text(value: object, /) -> bool:
    """Return whether a value is text that a file can hold."""
    return isinstance(value, str) and (value.isascii() or not any("\ud800" <= letter <= "\udfff" for letter in value))


def serialize(declaration: Declaration, /) -> tuple[object, Mapping[_Path, _Site]]:
    """Return the document of a declaration, and the file and line that wrote each path of it.

    A path without a line of its own was written at the line of the nearest path above it.

    Raises:
        ValueError: If JSON cannot hold some values, with the line and path of each.
    """
    positions: dict[int, Sequence[Any]] = {}
    sites: dict[_Path, _Site] = {}
    refusals: list[str] = []

    def refused(held: str, path: _Path, site: _Site) -> None:
        place = "".join(f"[{step}]" if isinstance(step, int) else f".{step}" for step in path).removeprefix(".")
        refusals.append(f"{site[0]}:{site[1]}: the value at `{place}` holds {held}")

    def rows(held: Any, stated: _Stated, path: _Path, site: _Site, above: tuple[object, ...]) -> object:
        items = dict(held) if isinstance(held, Mapping) else tuple(held)
        keys = items.keys() if isinstance(items, dict) else range(len(items))
        written = {key: ((site[0], line), source) for key, (line, source) in stated.items() if key in keys}
        sites.update({(*path, key): place for key, (place, _) in written.items()})
        if isinstance(items, dict):
            for key in filterfalse(_is_text, items):
                refused(f"{key!r} as a key", path, written.get(key, (site,))[0])
            return {key: walk(item, (*path, key), *written.get(key, (site, None)), above) for key, item in items.items()}
        return [walk(item, (*path, index), *written.get(index, (site, None)), above) for index, item in enumerate(items)]

    def walk(value: Any, path: _Path, site: _Site, source: ast.expr | None, above: tuple[object, ...]) -> object:
        is_reference = above and not isinstance(above[-1], Owned)
        match value:
            case None | int():
                return value
            case float() if isfinite(value):
                return value
            case str() if _is_text(value):
                return value
            case Declaration(_reference=str(reference)) if is_reference:
                return reference
            case Postgres() if is_reference and (app := next((holder for holder in above if isinstance(holder, App)), None)):
                match app:
                    case App(_record={"resources": Owned(_record=resources)}):
                        keys = [str(key) for key, row in resources.items() if row is value]
                    case _:
                        keys = []
                declared = f"as {' and '.join(keys)}. State one of these keys" if keys else "under no key"
                return keys[0] if len(keys) == 1 else refused(f"{value!r}, which {app!r} declares {declared}", path, site)
            case Owned(_record=held):
                return rows(held, _stated(source), path, site, (*above, value))
            case Declaration(_call=(code, instruction, builder, fields), _record=record, _tag=tag):
                line, end, _, column = (positions.get(id(code)) or positions.setdefault(id(code), tuple(code.co_positions())))[instruction // 2]
                file, calls = _source(code.co_filename)
                sites[path] = file, line
                stated = _stated(calls.get((end, column)), fields[: builder.co_argcount], dict(zip(builder.co_varnames, fields)))
                body = rows(record, stated, path if tag is None else (*path, tag), sites[path], (*above, value))
                return body if tag is None else {tag: body}
            case {} | [*_] if any(value is holder for holder in above):
                return refused("itself", path, site)
            case {} | [*_]:
                return rows(value, _stated(source), path, site, (*above, value))
            case FunctionType(__name__=name):
                return refused(f"the uncalled `{name}`", path, site)
            case _:
                return refused(repr(value), path, site)

    document = walk(declaration, (), ("", 0), None, ())
    if refusals:
        raise ValueError(*refusals)
    return document, sites


# --- [ENTRY_POINTS] ---------------------------------------------------------------------

if __name__ == "__main__":
    folder, named = sys.argv[1:]
    root, file = os.path.abspath(os.curdir), os.path.abspath(named)
    sys.dont_write_bytecode = True
    module = ModuleType(named.removesuffix(".py"))
    sys.modules[module.__name__] = module
    module.__file__ = file
    try:
        with open_code(file) as stream:
            code = compile(stream.read(), file, "exec")
        exec(code, vars(module))
        project = module.project if "project" in vars(module) else None
    except Exception as error:
        trace = link = error.__traceback__
        while link:
            while link.tb_next and link.tb_next.tb_frame.f_globals.get("__package__") == __package__:
                link.tb_next = link.tb_next.tb_next
            link = link.tb_next
        authored = trace and trace.tb_next
        sys.excepthook(type(error), error.with_traceback(authored), authored)
        sys.exit(1)
    if not isinstance(project, Backend):
        sys.exit(f"`{named}` must export `project` as a value returned by `backend(...)`")
    os.chdir(root)
    try:
        document, sites = serialize(project)
        texts = {"document.json": json.dumps(document), "positions.json": json.dumps([(path, *site) for path, site in sites.items()])}
    except (TypeError, ValueError) as refused:
        sys.exit("\n".join(f"`{named}` declares a backend JSON cannot hold: {refusal}" for refusal in refused.args))
    for written, text in texts.items():
        with open(os.path.join(folder, written), "x", encoding="utf-8") as stream:
            stream.write(text)

# --- [EXPORTS] --------------------------------------------------------------------------

__all__ = ["serialize"]
