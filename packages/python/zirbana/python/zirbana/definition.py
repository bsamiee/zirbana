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
