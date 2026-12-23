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
    try:
        exec(compile(definition.read_bytes(), module.__file__, "exec"), vars(module))
        declared = {id(value): (name, value) for name in tuple(vars(module)) if isinstance(value := getattr(module, name), _values.Declared)}
    except Exception as error:
        sys.stdout.flush()
        writers = error.__traceback__ and error.__traceback__.tb_next
        sys.excepthook(type(error), error.with_traceback(writers), writers)
        sys.exit(1)
    sys.stdout.flush()
    match tuple(declared.values()):
        case [(_, backend)]:
            pass
        case []:
            sys.exit(f"`{definition}` declares no backend: no module-level value is one `backend(...)` returned")
        case held:
            sys.exit(f"`{definition}` declares {len(held)} backends, {', '.join(f'`{name}`' for name, _ in held)}, where a definition declares one")
    try:
        document, sites = _values.serialize(backend, root)
        texts = {"document.json": json.dumps(document, allow_nan=False), "positions.json": json.dumps(sites)}
    except (RecursionError, TypeError, ValueError) as error:
        sys.exit(f"`{definition}` declares a backend JSON cannot hold: {error}")
    for name, text in texts.items():
        with Path(folder, name).open("x", encoding="utf-8") as file:
            file.write(text)
