"""Runner the engine starts to execute a Python definition and write the document it declares."""

import os
from pathlib import Path
import sys
import types
lazy import json
from zirbana import _kernel

# --- [COMPOSITION] ----------------------------------------------------------------------

if __name__ == "__main__":
    match sys.argv[1:], os.environ.get("ZIRBANA_OUTDIR"):
        case _, None:
            sys.exit("ZIRBANA_OUTDIR names no folder: the engine starts this runner and names the folder it reads")
        case [*_, named], str(folder):
            definition = Path(named)
        case _:
            sys.exit("no definition named: the engine starts this runner with the file it runs as its last argument")
    sys.dont_write_bytecode = True
    root = Path.cwd()
    module = sys.modules[definition.stem] = types.ModuleType(definition.stem)
    module.__file__ = str(definition.resolve())
    try:
        exec(compile(definition.read_bytes(), module.__file__, "exec"), vars(module))
        declared = {id(value): (name, value) for name in tuple(vars(module)) if isinstance(value := getattr(module, name), _kernel.Declared)}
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
        document, sites = _kernel.stated(backend, root)
        texts = {"document.json": json.dumps(document, allow_nan=False), "written.json": json.dumps(sites)}
    except (RecursionError, TypeError, ValueError) as error:
        sys.exit(f"`{definition}` declares a backend JSON cannot hold: {error}")
    for name, text in texts.items():
        with Path(folder, name).open("x", encoding="utf-8") as file:
            file.write(text)
