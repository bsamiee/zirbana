"""Print what each generated file reads from the values it is given."""

from collections.abc import Callable
from dataclasses import fields, is_dataclass
from importlib import import_module
import json
from pathlib import Path
import sys
from typing import Any

rows = [line.split("\t") for line in Path(sys.argv[1]).read_text(encoding="utf-8").splitlines()]


def show_cells(*held: object) -> None:
    """Write one row."""
    sys.stdout.write("\t".join(map(str, held)) + "\n")


def cells(value: object) -> list[tuple[str, str]]:
    """Return the properties of a connection, or the setting itself."""
    held = [(item.name, getattr(value, item.name)) for item in fields(value)] if is_dataclass(value) else [("", value)]
    return [(name, str(found).lower() if isinstance(found, bool) else str(found)) for name, found in held]


def report(app: str, form: str, entry: str, read: Callable[[], object], show: Callable[[object], None]) -> None:
    """Show what a read returns, or its refusal."""
    try:
        found = read()
    except LookupError as error:
        show_cells(app, form, entry, "refused", error)
    else:
        show(found)


for app in sys.argv[2:]:
    bindings = import_module(app)
    values = {name: value for owner, name, value in rows if owner == app}

    def whole(found: Any, app: str = app) -> None:
        """Print every entry of an app, then the forms a log would hold."""
        for item in fields(found):
            for name, held in cells(getattr(found, item.name)):
                show_cells(app, "whole", item.name, name, held)
        show_cells(app, "printed", "", "", repr(found))

    report(app, "whole", "", lambda: bindings.resources() if app == "server" else bindings.resources(values), whole)
    for name in filter(lambda name: name.startswith("get_"), vars(bindings)):
        entry = name.removeprefix("get_")

        def alone(value: object, app: str = app, entry: str = entry) -> None:
            """Print one entry."""
            for property_name, held in cells(value):
                show_cells(app, "alone", entry, property_name, held)

        report(app, "alone", entry, lambda name=name: getattr(bindings, name)(values), alone)
    if hasattr(bindings, "fixtures"):
        for name, held in vars(bindings.fixtures).items():
            if isinstance(held, bindings.Fixture):
                show_cells(app, "fixture", name, "", json.dumps(held.request))
