"""The runner of the declaring package, which the engine starts in a definition's folder as `python3 -m zirbana.definition backend.py`.

It runs the named file from its source as the module its stem names, as `python backend.py` runs it from its source, so a package or a stale bytecode
file of that name is never read in its place, a `__main__` block of it does not run, and no bytecode is written beside it. It finds the one module-level
value `backend(...)` returned, under any name, a lazy import's included, and writes it as `document.json`, with `written.json` beside it, into the
folder `ZIRBANA_OUTDIR` names. A file holding none or more than one is refused, naming what it holds, and a throw while the definition runs ends with
status 1 and the report `python backend.py` prints, from the writer's own first frame, after what stdout holds.
"""

import json
import os
import sys
import types
from pathlib import Path

from zirbana import _kernel

if __name__ == "__main__":
    folder = os.environ.get("ZIRBANA_OUTDIR")
    if folder is None:
        sys.exit("ZIRBANA_OUTDIR names no folder: the engine starts this runner and names the folder it reads")
    definition = Path(sys.argv[1])
    sys.dont_write_bytecode = True
    module = sys.modules[definition.stem] = types.ModuleType(definition.stem)
    module.__file__ = str(definition.resolve())
    try:
        exec(compile(definition.read_bytes(), module.__file__, "exec"), vars(module))
        declared = {id(value): (name, value) for name in tuple(vars(module)) if isinstance(value := getattr(module, name), _kernel.Declared)}
    except Exception as error:
        # Shown as `python backend.py` shows it: what stdout holds first, then the traceback past this frame, given to `sys.excepthook`, the hook a
        # writer can set.
        sys.stdout.flush()
        writers = error.__traceback__ and error.__traceback__.tb_next
        sys.excepthook(type(error), error.with_traceback(writers), writers)
        raise SystemExit(1) from None
    match tuple(declared.values()):
        case ((_, document),):
            try:
                texts = json.dumps(_kernel.stated(document), allow_nan=False), json.dumps(tuple(_kernel.placed(document)))
            except (TypeError, ValueError) as error:
                sys.exit(f"`{definition}` declares a backend JSON cannot hold: {error}")
            for name, text in zip(("document.json", "written.json"), texts, strict=True):
                with (Path(folder) / name).open("x") as file:
                    file.write(text)
        case ():
            sys.exit(f"`{definition}` declares no backend: no module-level value is one `backend(...)` returned")
        case held:
            sys.exit(f"`{definition}` declares {len(held)} backends, {', '.join(f'`{name}`' for name, _ in held)}, where a definition declares one")
