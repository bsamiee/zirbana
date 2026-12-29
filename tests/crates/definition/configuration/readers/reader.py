"""Print what each generated file reads from the variables it is given."""

from collections.abc import Callable, Iterator
from dataclasses import fields, is_dataclass
from importlib import import_module
import json
from os import environ
import sys


def show(*held: object) -> None:
    """Write one row."""
    sys.stdout.write("\x1f".join(map(str, held)) + "\x1e")


def cells(name: str, held: object) -> Iterator[tuple[str, object]]:
    """Return each value below a name."""
    if is_dataclass(held):
        for field in (field for field in fields(held) if field.name != "message"):
            yield from cells(name + field.name, getattr(held, field.name))
    else:
        yield name, "absent" if held is None else str(held).lower() if isinstance(held, bool) else held


def report(app: str, form: str, entry: str, read: Callable[..., object], values: dict[str, str] | None) -> None:
    """Show what a read returns and prints, or its refusal."""
    try:
        found = read(values)
    except LookupError as error:
        show(app, f"{form} refused", entry, error)
    else:
        for name, held in cells(entry, found):
            show(app, form, name, held)
        show(app, "printed", entry, repr(found))


def given(app: str) -> dict[str, str]:
    """Return the variables meant for one app."""
    return {name.removeprefix(f"{app}/"): text for name, text in environ.items() if name.startswith(f"{app}/")}


sys.path.insert(0, "")
for app in sys.argv[1:]:
    bindings = import_module(app)
    values = None if app == "server" else given(app)
    report(app, "whole", "", bindings.resources, values)
    for name, held in vars(bindings).items():
        if name.startswith("get_"):
            report(app, "alone", name.removeprefix("get_"), held, values)
    if hasattr(bindings, "fixtures"):
        for name, held in vars(bindings.fixtures.app.resources).items():
            if name[0] != "_":
                show(app, "fixture", name, json.dumps([held.key, held.request, held.local], separators=(",", ":")))
        for name, held in vars(bindings.fixtures.app.processes).items():
            if name[0] != "_":
                show(app, "process", name, held.key)
                for part, text in cells(name, held.read(given("leased"))):
                    show(app, "process", part, text)
