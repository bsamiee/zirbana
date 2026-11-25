"""The runner of the declaring package, which the engine starts in a definition's folder as `python3 -m zirbana.definition backend.py`.

It imports the definition as the module its file names, so a `__main__` block of it does not run, writing no bytecode beside it, finds the one
module-level value `backend(...)` returned, under any name, and writes it as `document.json`, with `written.json` beside it, into the folder
`ZIRBANA_OUTDIR` names. A file holding none or more than one is refused, naming what it holds, and a throw while the definition runs ends with status 1
and the report `python backend.py` prints, from the writer's own first frame.
"""

import json
import os
import sys
from pathlib import Path

from zirbana import _kernel

if __name__ == "__main__":
    definition = Path(sys.argv[1])
    sys.dont_write_bytecode = True
    try:
        module = __import__(definition.stem)
    except Exception as error:
        # Shown as `code.InteractiveInterpreter` shows what it runs: the traceback past this frame, where the import statement's own machinery left no
        # frame of `importlib`, given to `sys.excepthook`, the hook a writer can set.
        writers = error.__traceback__ and error.__traceback__.tb_next
        sys.excepthook(type(error), error.with_traceback(writers), writers)
        sys.exit(1)
    declared = {id(value): (name, value) for name, value in vars(module).items() if isinstance(value, _kernel.Declared)}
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
