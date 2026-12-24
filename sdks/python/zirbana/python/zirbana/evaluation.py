"""Evaluator the engine starts to run a Python definition and write the document it declares."""

from pathlib import Path
import sys
import types
lazy import json
from zirbana import _values

# --- [ENTRY_POINTS] ---------------------------------------------------------------------

if __name__ == "__main__":
    match sys.argv[1:]:
        case [folder, named]:
            definition = Path(named)
        case _:
            sys.exit("the evaluator takes the folder it writes to and the definition it runs")
    sys.dont_write_bytecode = True
    root = Path.cwd()
    module = sys.modules[definition.stem] = types.ModuleType(definition.stem)
    module.__file__ = str(definition.resolve())
    export = "project"
    try:
        exec(compile(definition.read_bytes(), module.__file__, "exec"), vars(module))
        project = getattr(module, export) if export in vars(module) else None
    except Exception as error:
        sys.stdout.flush()
        writers = error.__traceback__ and error.__traceback__.tb_next
        sys.excepthook(type(error), error.with_traceback(writers), writers)
        sys.exit(1)
    sys.stdout.flush()
    if not (isinstance(project, _values.Written) and project.kind == "backend"):
        sys.exit(f"`{definition}` must export `{export}` as a value returned by `backend(...)`")
    try:
        document, sites = _values.serialize(project, root)
        texts = {"document.json": json.dumps(document, allow_nan=False), "positions.json": json.dumps(sites)}
    except (RecursionError, TypeError, ValueError) as error:
        sys.exit(f"`{definition}` declares a backend JSON cannot hold: {error}")
    for name, text in texts.items():
        with Path(folder, name).open("x", encoding="utf-8") as file:
            file.write(text)
