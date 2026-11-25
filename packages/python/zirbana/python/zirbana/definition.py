"""The runner of the declaring package, which the engine starts in a definition's folder as `python3 -m zirbana.definition backend.py`.

It imports the definition as the module its file names, so a `__main__` block of it does not run, finds the one module-level value `backend(...)` returned,
under any name, and writes it as `document.json`, with `written.json` beside it, into the folder `ZIRBANA_OUTDIR` names. A file holding none or more than
one is refused, naming what it holds, and a throw while the definition runs ends with Python's own report and status 1.
"""

import json
import os
import sys
from importlib import import_module
from pathlib import Path

from zirbana import _kernel

if __name__ == "__main__":
    definition = Path(sys.argv[1])
    declared = {id(value): (name, value) for name, value in vars(import_module(definition.stem)).items() if id(value) in _kernel.backends and _kernel.backends[id(value)] is value}
    match tuple(declared.values()):
        case ((_, document),):
            folder = Path(os.environ["ZIRBANA_OUTDIR"])
            with (folder / "document.json").open("x") as stated, (folder / "written.json").open("x") as placed:
                json.dump(_kernel.stated(document), stated)
                json.dump(tuple(_kernel.placed(document)), placed)
        case ():
            sys.exit(f"`{definition}` declares no backend: no module-level value is one `backend(...)` returned")
        case held:
            sys.exit(f"`{definition}` declares {len(held)} backends, {', '.join(f'`{name}`' for name, _ in held)}, where a definition declares one")
