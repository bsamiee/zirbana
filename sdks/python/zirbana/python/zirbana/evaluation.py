"""Evaluator the engine starts to run a Python definition and write the document it declares."""

import ast
from collections.abc import Iterator, Mapping, Sequence
from copy import replace
from functools import cache
from io import open_code
from itertools import takewhile
import json
import linecache
from math import isfinite
import os
import site
from string.templatelib import Template
import sys
import sysconfig
from types import CodeType, FunctionType, ModuleType, TracebackType
from typing import Any, NamedTuple
from zirbana import App, Backend
from zirbana._values import addresses, Data, Declaration, Field, holders, keys, Owned, parts, Recorded, Setting, under, Unresolved

# --- [TYPES] ----------------------------------------------------------------------------

type _Path = tuple[object, ...]
type _Site = tuple[str, int]
type _Stated = Mapping[object, tuple[int, ast.expr]]


class _Node(NamedTuple):
    """Part of the document: a value or its rows, the line that wrote it, and what JSON cannot hold of it."""

    content: float | str | dict[Any, _Node] | tuple[_Node, ...] | None
    site: _Site
    refusals: tuple[tuple[_Site, str], ...] = ()

    def document(self) -> object:
        """Return the part as JSON holds it."""
        match self.content:
            case dict(rows):
                return {key: row.document() for key, row in rows.items()}
            case tuple(rows):
                return [row.document() for row in rows]
            case value:
                return value

    def walk(self, path: _Path = (), /) -> Iterator[tuple[_Path, _Node]]:
        """Yield this part and each part below it, with its path."""
        yield path, self
        match self.content:
            case dict(rows):
                yield from (*row.walk((*path, key)) for key, row in rows.items())
            case tuple(rows):
                yield from (*row.walk((*path, index)) for index, row in enumerate(rows))
            case _:
                return


class _Scope(NamedTuple):
    """Place of a value: the line and expression that wrote it, and what holds it from the backend inwards."""

    site: _Site = ("", 0)
    source: ast.expr | None = None
    above: tuple[object, ...] = ()

    @property
    def takes_references(self) -> bool:
        """Whether a declaration here stands for one that is declared elsewhere."""
        return bool(self.above) and not isinstance(self.above[-1], Owned)

    def holds(self, value: object, /) -> bool:
        """Return whether the value holds this place itself."""
        return any(value is holder for holder in self.above)

    def within(self, *holders: object) -> _Scope:
        """Return the place of what these hold, from the outer one inwards."""
        return replace(self, above=(*self.above, *holders))

    def refuse(self, held: str, /) -> _Node:
        """Return the node of a value that JSON cannot hold."""
        return _Node(None, self.site, ((self.site, held),))


class _Reads:
    """Files this program reads and folders it lists, as the audit events of Python announce them."""

    def __init__(self) -> None:
        """Start without any."""
        self._paths = set[str]()
        self._is_partial = False
        self._standard = _folders(sysconfig.get_path("stdlib"), sysconfig.get_path("platstdlib"))

    def observe(self, event: str, arguments: tuple[Any, ...], /) -> None:
        """Note what an event reads. Other programs, other interpreters and native code announce nothing."""
        match event, arguments:
            case "open", (str() | bytes() | os.PathLike() as path, _, int(flags)) if flags & os.O_ACCMODE != os.O_WRONLY:
                self._paths.add(os.path.abspath(os.fsdecode(path)))
            case (("os.listdir" | "os.scandir"), (None | str() | bytes() | os.PathLike() as path, *_)) if sys._getframe(1).f_code.co_filename != "<frozen importlib._bootstrap_external>":
                self._paths.add(os.path.abspath(os.fsdecode(path or ".")))
            case "import", (_, str(library), *_) if not os.path.realpath(library).startswith(self._standard):
                self._is_partial = True
            case "cpython.PyInterpreterState_New" | "ctypes.dlopen" | "os.fork" | "os.forkpty" | "os.posix_spawn" | "os.system" | "subprocess.Popen", _:
                self._is_partial = True
            case _:
                pass

    def report(self) -> Mapping[str, object]:
        """Return the paths without the files of packages and of Python itself, and the folders of packages, which change with each one that an installer adds or removes.

        A test for an absent file is in none of them, as Python announces only what it opens.
        """
        packages = {*site.getsitepackages(), site.getusersitepackages()}
        installed = (*self._standard, *_folders(*packages, os.path.join(__file__, os.pardir)))
        modules = (getattr(module, "__file__", None) for module in tuple(sys.modules.values()))
        sources = {path for path in self._paths if not path.endswith(".pyc")} | {os.path.abspath(file) for file in modules if isinstance(file, str)}
        paths = {path for source in sources for path in (source, os.path.realpath(source)) if not os.path.join(os.path.realpath(path), "").startswith(installed)}
        return {"paths": [os.fsencode(path).decode(errors="replace") for path in sorted(paths | packages)], "coverage": "partial" if self._is_partial else "reads"}


# --- [OPERATIONS] -----------------------------------------------------------------------

# --- [SOURCE_LOCATIONS]


@cache
def _source(file: str, /) -> tuple[str, Mapping[tuple[int | None, int | None], ast.Call]]:
    """Return the relative name of a file, and its calls by the position each one ends at."""
    tree = ast.parse("".join(linecache.getlines(file)), file)
    return os.path.relpath(file), {(node.end_lineno, node.end_col_offset): node for node in ast.walk(tree) if isinstance(node, ast.Call)}


@cache
def _positions(code: CodeType, /) -> Sequence[tuple[int | None, int | None, int | None, int | None]]:
    """Return the start line, end line, start column and end column of each instruction."""
    return tuple(code.co_positions())


def _called(code: CodeType, instruction: int, builder: CodeType, fields: Sequence[str], /) -> tuple[_Site, _Stated]:
    """Return where a builder was called, and the line and expression of each field stated there."""
    line, end, _, column = _positions(code)[instruction // 2]
    file, calls = _source(code.co_filename)
    return (file, line or 0), _stated(calls.get((end, column)), fields[: builder.co_argcount], dict(zip(builder.co_varnames, fields)))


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


# --- [DOCUMENT]


def serialize(declaration: Declaration, /) -> tuple[object, Mapping[_Path, _Site]]:
    """Return the document of a declaration, and the file and line that wrote each path of it.

    Raises:
        ValueError: If JSON cannot hold some values, with the line and path of each.
    """
    root = _node(declaration, _Scope())
    nodes = dict(root.walk())
    if refusals := [f"{file}:{line}: the value at `{_place(path)}` holds {held}" for path, node in nodes.items() for (file, line), held in node.refusals]:
        raise ValueError(*refusals)
    return root.document(), {path: node.site for path, node in nodes.items()}


def _place(path: _Path, /) -> str:
    return "".join(f"[{step}]" if isinstance(step, int) else f".{step}" for step in path).removeprefix(".")


def _node(value: Any, scope: _Scope, /) -> _Node:
    """Return the part of the document that a value writes at its place. A declaration taken from the app that holds it is a reference everywhere."""
    match value:
        case None | int():
            return _Node(value, scope.site)
        case float() if isfinite(value):
            return _Node(value, scope.site)
        case str() if _is_text(value):
            return _Node(value, scope.site)
        case Field(_producer=producer, _name=name):
            return _output(value, producer, name, scope)
        case Data(content):
            return _data(content, scope)
        case Template():
            return _rows({"join": {"parts": parts(value)}}, {}, scope.within(value))
        case Setting(_address=address) if scope.takes_references or address is not None:
            return _output(value, value, "value", scope)
        case Setting(_call=call, _record=record):
            (file, line), stated = _called(*call)
            line, source = stated.get("value", (line, None))
            return _node(record, _Scope((file, line), source, (*scope.above, value)))
        case Recorded(_call=call, _reference=str(reference)) if scope.takes_references:
            return _Node(reference, _called(*call)[0])
        case Declaration(_reference=str(reference)) if scope.takes_references:
            return _Node(reference, scope.site)
        case Declaration(_address=str(address), _tag=str()) if scope.above:
            return _Node(address, scope.site)
        case Declaration(_address=None, _segment=str()) if scope.takes_references:
            app = next((holder for holder in scope.above if isinstance(holder, App)), None)
            match keys(app, value):
                case _ if app is None:
                    return _address(value, value, scope)
                case (key,):
                    return _Node(key, scope.site)
                case names:
                    return scope.refuse(f"{value!r}, which {app!r} declares {under(names, 'State one of these keys')}")
        case Owned(_record=rows):
            return _rows(rows, _stated(scope.source), scope.within(rows, value))
        case Declaration(_call=call, _record=record, _tag=tag):
            call_site, stated = _called(*call)
            body = _rows(record, stated, _Scope(call_site, None, (*scope.above, value)))
            return body if tag is None else _tagged(tag, body)
        case {} | [*_]:
            return scope.refuse("itself") if scope.holds(value) else _rows(value, _stated(scope.source), scope.within(value))
        case FunctionType(__name__=name):
            return scope.refuse(f"the uncalled `{name}`")
        case _:
            return scope.refuse(repr(value))


def _data(content: object, scope: _Scope, /) -> _Node:
    """Return plain data with a tag on each map and list, which tells a map of data from an expression."""
    match content:
        case None | str() | int() | float() | Unresolved() | Template():
            return _node(content, scope)
        case {} | [*_] if scope.holds(content):
            return scope.refuse("itself")
        case {**fields}:
            return _tagged("object", _rows({key: Data(row) for key, row in fields.items()}, _stated(scope.source), scope.within(content)))
        case [*items]:
            return _tagged("array", _rows(tuple(map(Data, items)), _stated(scope.source), scope.within(content)))
        case _:
            return scope.refuse(f"{content!r}, which is neither plain data nor a value")


def _output(value: object, producer: Declaration, name: str, scope: _Scope, /) -> _Node:
    """Return the reference to a field that one declaration has."""
    match _address(value, producer, scope):
        case _Node(content=str(address)):
            return _rows({"output": {"from": address, "field": name}}, {}, scope)
        case refused:
            return refused


def _address(value: object, producer: Declaration, scope: _Scope, /) -> _Node:
    """Return the address of a declaration below the app that holds it: the one around its reader, or the only one of the backend."""
    candidates = holders(producer, scope.above)
    match addresses(producer, candidates), candidates:
        case (address,), _:
            return _Node(address, scope.site)
        case (), _:
            return scope.refuse(f"{value!r}, which no app declares")
        case _, (holder,):
            return scope.refuse(f"{value!r}, which {holder!r} declares {under(keys(holder, producer), 'Declare one for each key')}")
        case several, _:
            return scope.refuse(f"{value!r}, which is {' and '.join(several)}. Take it from one app, as `api.resource(db)` or `api.setting(title)` does")


def _rows(rows: Any, stated: _Stated, scope: _Scope, /) -> _Node:
    """Return a map or list whose rows stand at the lines that state them, and otherwise at its own."""
    places = {key: replace(scope, site=(scope.site[0], line), source=source) for key, (line, source) in stated.items()}
    unstated = replace(scope, source=None)
    match rows:
        case {**fields}:
            refusals = tuple((places.get(key, unstated).site, f"{key!r} as a key") for key in fields if not _is_text(key))
            return _Node({key: _node(row, places.get(key, unstated)) for key, row in fields.items()}, scope.site, refusals)
        case _:
            return _Node(tuple(_node(row, places.get(index, unstated)) for index, row in enumerate(rows)), scope.site)


def _tagged(tag: str, node: _Node, /) -> _Node:
    return _Node({tag: node}, node.site)


def _is_text(value: object, /) -> bool:
    """Return whether a value is text that a file can hold, which no half of a surrogate pair is."""
    return isinstance(value, str) and value.encode(errors="ignore").decode() == value


# --- [PROCESS]


def _folders(*paths: str) -> tuple[str, ...]:
    """Return each folder as the start of the paths in it."""
    return tuple(os.path.join(os.path.realpath(path), "") for path in paths)


def _entries(trace: TracebackType | None, /) -> Iterator[TracebackType]:
    while trace is not None:
        yield trace
        trace = trace.tb_next


def _authored(trace: TracebackType | None, /) -> TracebackType | None:
    """Return a traceback without the entries of this package."""
    entries = [entry for entry in _entries(trace) if entry.tb_frame.f_globals.get("__package__") != __package__]
    for entry, following in zip(entries, (*entries[1:], None)):
        entry.tb_next = following
    return next(iter(entries), None)


def _run(definition: str, /) -> object:
    """Run a definition as an ordinary module, and return its `project`. A failure ends the program as Python ends one."""
    file, module = os.path.abspath(definition), ModuleType(definition.removesuffix(".py"))
    module.__file__ = file
    sys.modules[module.__name__] = module
    try:
        with open_code(file) as stream:
            code = compile(stream.read(), file, "exec")
        exec(code, vars(module))
        return module.project if "project" in vars(module) else None
    except Exception as error:
        trace = _authored(error.__traceback__)
        sys.excepthook(type(error), error.with_traceback(trace), trace)
        sys.exit(1)


def _evaluate(output: str, definition: str, /) -> None:
    """Write the document of a definition, the line of each part of it, and what was read for it."""
    root, reads = os.path.abspath(os.curdir), _Reads()
    sys.dont_write_bytecode = True
    sys.addaudithook(reads.observe)
    project = _run(definition)
    if not isinstance(project, Backend):
        sys.exit(f"`{definition}` must export `project` as a value returned by `backend(...)`")
    os.chdir(root)
    try:
        document, sites = serialize(project)
    except (TypeError, ValueError) as refused:
        sys.exit("\n".join(f"`{definition}` declares a backend JSON cannot hold: {refusal}" for refusal in refused.args))
    written = {"document": document, "positions": [(path, *place) for path, place in sites.items()], "reads": reads.report()}
    for name, content in written.items():
        with open(os.path.join(output, f"{name}.json"), "x", encoding="utf-8") as stream:
            stream.write(json.dumps(content))


# --- [ENTRY_POINTS] ---------------------------------------------------------------------

if __name__ == "__main__":
    _evaluate(*sys.argv[1:])

# --- [EXPORTS] --------------------------------------------------------------------------

__all__ = ["serialize"]
