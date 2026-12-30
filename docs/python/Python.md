# [PYTHON]

CPython, `ty` and `ruff` as this repository's code meets them. The SDK, its tests and the definitions that import it run on Python 3.15. [Functional Python](../functional/Python.md) lists the older forms for modules that run on an app's own interpreter.

Use functional Python for the form to give code, and [architecture](../architecture/Python.md) for modules, exports and generated files.

## [01]-[IMPORTS]

[`lazy`](https://docs.python.org/3.15/reference/simple_stmts.html#lazy-imports) binds a proxy and loads the module when code first reads the name. Programs without the optional packages must still import the SDK, so check what reads each lazy name while a module loads.

| [INDEX] | [LOADS_THE_MODULE]                                            | [STAYS_LAZY]                                                      |
| :-----: | :------------------------------------------------------------ | :---------------------------------------------------------------- |
|  [01]   | Field of a `@dataclass`, also `ClassVar`, `InitVar` or quoted | Annotation in a plain class, an `Enum` or a plain subclass        |
|  [02]   | Field of a `NamedTuple` or `TypedDict`                        | Same field in quotes                                              |
|  [03]   | Attribute of a `Protocol`                                     | Property or method of a `Protocol`                                |
|  [04]   | Base class and its type arguments                             | Bound or default of a type parameter, value of a `type` statement |
|  [05]   | Decorator, default argument, module constant                  | Annotations of a function, also under `cache` or `wraps`          |
|  [06]   | `inspect.signature`, `get_type_hints`, `get_annotations`      | `dir` and `vars` of the module                                    |
|  [07]   | `from <module> import <Name>` of a name lazy there            | `lazy from <module> import <Name>`                                |

`@dataclass` evaluates the annotations of its class to tell fields from class variables. One lazy type in a field therefore loads its module with every import of the class. Name such a type in a `type` statement and annotate the field with it (`type Follow = RunFollow | None`). The field then holds the alias, and its value loads the module when something asks for it.

- Missing packages raise `ModuleNotFoundError` at each read of the name, also from `hasattr(module, "<Name>")`
- Python searches for the module at that read, with the `sys.path` of the moment
- `"<package>" in sys.modules` tells whether the program already uses a package, and loads nothing
- Import a name that annotations alone read with `lazy`. `if TYPE_CHECKING:` around the import does no more
- `python -X importtime=2 -c "import <module>"` lists what an import loads. Workers pay for each line of it
- `python -m <package>.<module>` runs the package's `__init__.py` first and puts the working directory on `sys.path`, unless given `-P`
- That module is `__main__` in `sys.modules`. Importing it by its own name runs the body again and makes second copies of its classes
- `importlib.metadata.distribution(<name>).files` is `None` when the installer kept no record. `PackagePath.locate()` gives the path of a file

## [02]-[PATTERNS]

`match` tries its cases in order, by the rules of the [reference](https://docs.python.org/3.15/reference/compound_stmts.html#the-match-statement).

- `case {}` accepts every mapping, and `case []` the empty sequence alone
- `case dict()` misses a `frozendict` and a `MappingProxyType`, which `case {**rows}` accepts
- `case int()` accepts `True`. Put `case bool()` before it where they differ
- Sequence patterns refuse `str`, `bytes` and `bytearray`. A starred name binds a new `list`, and `**rows` a new `dict`
- Class patterns read attributes, so properties run. Keyword-only fields have no position and match by name

## [03]-[TYPES]

`ty` checks this repository with every rule as an error and stricter [settings](https://docs.astral.sh/ty/reference/configuration/), in the root `pyproject.toml`. Return types are inferred where none is stated, and a test proves this much:

| [INDEX] | [TEST]                                               | [TYPE_AFTERWARDS]                                                 |
| :-----: | :--------------------------------------------------- | :---------------------------------------------------------------- |
|  [01]   | `isinstance(value, dict)`, `case dict() as rows`     | Dictionary of unknown keys, whose `rows[key]` is refused          |
|  [02]   | `case {**rows}`, `case [*rows]`                      | `dict[object, object]`, `list[object]`                            |
|  [03]   | `case {"id": str(name)}`                             | `name` is `str`, and a union of `TypedDict` classes narrows       |
|  [04]   | `text == "queued"`, `text in WORDS`, `case "queued"` | `str` as before, since a subclass can compare equal               |
|  [05]   | Same tests over a `Literal` union or an enum         | That literal or member                                            |
|  [06]   | `TypeIs[State]` predicate over `get_args`            | `State`, and the other types of the input when it returns `False` |

`ty` keeps the narrowed type of an attribute (`self.child`) across an `await`, where another task can write it. Bind the value to a name first.

### [03.1]-[RULES]

`ty` leaves these rules off by default. Each refuses a form that runs and can be wrong:

| [INDEX] | [RULE]                              | [REFUSED]                                | [FORM]                                         |
| :-----: | :---------------------------------- | :--------------------------------------- | :--------------------------------------------- |
|  [01]   | `unsound-return`                    | `Any` returned as `int`                  | Pattern or `TypeIs` that proves it             |
|  [02]   | `unsound-assignment`                | `count: int = json.loads(text)`          | `object`, narrowed by the first `match`        |
|  [03]   | `truthiness-test-of-none-union`     | `if rows` over `Sequence[str] \| None`   | `if rows is not None`                          |
|  [04]   | `non-exhaustive-match`              | `match` that can end without a case      | Every case, the last one without a guard       |
|  [05]   | `possibly-unresolved-reference`     | Name bound in one branch, read after it  | Expression that yields the value               |
|  [06]   | `dynamic-function-decorator-return` | Decorator that returns `Any`             | `[**P, R]` with `Callable[P, R]` in and out    |
|  [07]   | `redundant-condition-strict`        | Test whose answer the types already give | No test, or `object` where outside data enters |
|  [08]   | `blanket-ignore-comment`            | `# ty: ignore`                           | Correct code. Tests of misuse name the rule    |

`ty` counts a guarded case toward coverage only when it can prove the guard, so `if n >= 0` beside `if n < 0` leaves a `match` open.

### [03.2]-[RELATIONS]

- Constraints (`[T: (str, bytes)]`) return the listed type, so a subclass such as a secret comes back as `str`. A bound (`[T: str]`) keeps it
- `TypeForm[T]` takes any type expression, unions included, and `type[T]` a class
- Checkers infer variance from the members that use a parameter. One without a use is covariant, and under `ty` takes every type, also for an input
- Give such an input a member that takes it, or state it with `TypeVar`. A member that takes and returns it makes it exact
- `str` is a `Sequence[str]`. To refuse a lone string, take a `Protocol` whose `__contains__` accepts any `object`, as lists and tuples have it
- `type Port = int` is `int` to a checker and an object of its own at run time, so a table of parsers can have a row for each

### [03.3]-[DECLARATIONS]

- `closed=True` promises that a `TypedDict` has no other keys, so a misspelled keyword in `**options: Unpack[Options]` is an error
- Class syntax needs identifiers as keys. `TypedDict("Failure", {"class": str})` takes any key, and evaluates its values at once
- `typing.get_type_hints` adds inherited annotations, and drops `Annotated` and `NotRequired` unless `include_extras=True`
- `get_origin(Box[int])` is `Box`, the class to call and to give to `fields`. `fields` leaves out every `ClassVar`
- `sentinel("KEEP")` makes a new object at every call. Bind it once at module level under the same name, which also lets it be pickled

## [04]-[WIRE_VALUES]

Engine and SDK exchange JSON. Python's [codec](https://docs.python.org/3.15/library/json.html) accepts and writes more than JSON allows, and turns some values into others without a word.

| [INDEX] | [VALUE]                        | [CODEC]                                      | [FORM]                                       |
| :-----: | :----------------------------- | :------------------------------------------- | :------------------------------------------- |
|  [01]   | `nan`, `inf`                   | Written as `NaN`, which other readers refuse | `allow_nan=False`                            |
|  [02]   | `1e400`, `NaN` in a document   | Read as `inf` and `nan`                      | `parse_constant`, then `isfinite`            |
|  [03]   | Whole number of any size       | Exact in both directions, up to 4300 digits  | Range test where the peer reads 64 bits      |
|  [04]   | `1.0`, `1E2`                   | `float`                                      | Test for `int` refuses them                  |
|  [05]   | `True` where a number belongs  | Passes `isinstance(value, int)`              | `type(value) is int`, or `case bool()` first |
|  [06]   | Keys `1` and `"1"`             | Both written as `"1"`                        | Text keys                                    |
|  [07]   | Name twice in one object       | Last value wins                              | `object_pairs_hook` where it matters         |
|  [08]   | `tuple`                        | Read back as `list`                          | `array_hook=tuple`                           |
|  [09]   | `UserList`, `MappingProxyType` | `TypeError`                                  | `default=`, or `list` and `dict` before it   |
|  [10]   | Lone surrogate (`"\ud800"`)    | Read, and written as an escape others refuse | `errors="backslashreplace"`, or a refusal    |
|  [11]   | Very deep nesting              | `RecursionError`, which is no `ValueError`   | Both named in the `except` clause            |

With `ensure_ascii=False` a lone surrogate raises `UnicodeEncodeError` at `encode`, which is a `ValueError`. Encode a message before you start what depends on it.

### [04.1]-[TEXT]

- `str.splitlines` also splits at `\x1e`, `\x85` and `\u2028`. `bytes.splitlines` splits at `\n` and `\r`, and stream readers at `\n` alone
- `json.dumps` without `indent` writes no line break, so one document fits one line whatever its text holds
- `int` accepts surrounding spaces, `_`, `+` and the digits of every script, and `\d` those digits too. Check a grammar with `fullmatch` and `[0-9]`
- `re.match(r"[0-9]+$", text)` accepts a final newline, and `fullmatch` does not

### [04.2]-[TIME]

- `delay // timedelta.resolution` is an exact count of microseconds. `total_seconds()` rounds long durations
- `datetime.fromisoformat` reads `Z` and drops digits past the microsecond. Send a timestamp back as the text that came

## [05]-[TASKS]

[Tasks](https://docs.python.org/3.15/library/asyncio-task.html) run until their coroutine waits. `create_task` starts one at the next turn of the loop, and with `eager_start=True` inside the call, where it can already finish.

- Tasks cancelled before their first turn never start, so their `finally` does not run. Start one whose cleanup must run with `eager_start=True`
- Tasks copy the context when they are created. What a child sets stays its own, and an object that a variable refers to is shared
- Code that is awaited without a task shares the context of its caller, so what it sets remains
- Callbacks of a future run in a later turn, also when the future was done before
- Generators keep their `with` blocks open at `yield`. Wrap one in `closing` or `aclosing` when its reader may stop early
- Generators under `@contextmanager` see an exception of the block at their `yield`. Catching it there without raising hides it

| [INDEX] | [WAIT]               | [FAILURE]                                       | [CANCELLED_CALLER]      |
| :-----: | :------------------- | :---------------------------------------------- | :---------------------- |
|  [01]   | `TaskGroup`          | Cancels the others, waits and raises a group    | Cancels all and waits   |
|  [02]   | `await task`         | Raises it                                       | Cancels the task        |
|  [03]   | `gather`             | Raises the first, and the others keep running   | Cancels all             |
|  [04]   | `asyncio.wait`       | Raises nothing. Read `exception()` of each task | Leaves them running     |
|  [05]   | `await shield(task)` | Raises it                                       | Leaves the task running |

### [05.1]-[CANCELLATION]

`cancel` asks. The task gets `CancelledError` at the `await` where it stands, and decides what follows.

- Another `cancel` interrupts an `await` inside the cleanup of the first
- Code that catches a cancellation and goes on breaks `timeout` and `TaskGroup` above it, which are built on it
- `task.cancelling()` counts requests. It tells a cancelled caller apart from an awaited task that was cancelled by itself
- `asyncio.timeout` turns its own cancellation into `TimeoutError` at the end of its block. Catch it outside
- `to_thread` returns at once when cancelled, and its function runs on to the end

### [05.2]-[SIGNALS]

- Python runs a handler in the main thread of the main interpreter, and only that thread can set one. Elsewhere `signal.signal` raises `ValueError`
- `event.set()` in such a handler or in another thread does not wake a loop that sleeps. `loop.call_soon_threadsafe(event.set)` does
- `loop.add_signal_handler` wakes the loop and replaces the handler of the program. Look at `signal.getsignal` before you take a signal over
- Restore `SIG_DFL` in the handler that starts a drain, so that a second signal ends the process
- Signals have one handler per process. Workers of every loop register with it while they run, and the last one puts the earlier handler back

## [06]-[PROCESSES]

Pipes have a small buffer. When a child fills one, it waits until somebody reads, and a parent that waits for the child waits forever. Read every pipe you open at the same time, and write the input beside the reading.

```python
from asyncio import StreamReader, StreamWriter, TaskGroup
from asyncio.subprocess import Process
from collections.abc import Callable
from contextlib import suppress


async def exchange(child: Process, request: bytes, note: Callable[[bytes], object], /) -> tuple[int, bytes]:
    async def send(writer: StreamWriter) -> None:
        with suppress(BrokenPipeError, ConnectionResetError):
            writer.write(request)
            await writer.drain()
        writer.close()

    async def listen(errors: StreamReader) -> None:
        async for line in errors:
            note(line)

    match child.stdin, child.stdout, child.stderr:
        case StreamWriter() as writer, StreamReader() as output, StreamReader() as errors:
            try:
                async with TaskGroup() as group:
                    group.create_task(send(writer))
                    group.create_task(listen(errors))
                    reply = group.create_task(output.read())
                return await child.wait(), reply.result()
            except BaseException:
                with suppress(ProcessLookupError):
                    child.terminate()
                raise
            finally:
                await child.communicate()
        case _:
            raise ValueError("The child was started without its three pipes")
```

Children may answer before they read all of their input, so a broken pipe while sending decides nothing. After a failure or a cancellation the child gets time to write its record, and `communicate` drains the pipes and collects its status.

- `asyncio` raises `ProcessLookupError` for `terminate` and `kill` on a child that ended. `Popen` does nothing there
- `wait` ends with the child. End of file comes when the last descendant closes the pipe, so `communicate` can take longer
- `Popen.communicate` can be called again after `TimeoutExpired` and returns all output from the start. The child is still running then
- Cancelling a read or `communicate` leaves the child running
- `Popen` as a context manager waits for the child when the block ends, also after an exception
- Programs named without a path are searched for on the `PATH` in `env=`, and relative paths start at `cwd=`
- Missing programs and a missing `cwd` raise the same `FileNotFoundError`. Its `filename` tells which one it was
- Put the folder of `sys.executable` first on that `PATH` when the child starts `python3` itself, so it finds this interpreter and its packages

### [06.1]-[FRAMES]

- Reads return what has arrived, which can end inside a character, a line or a message. Collect bytes, and decode a whole frame
- `readline` and `async for` raise `ValueError` for a line over `limit` (64 KiB) and lose what they had of it. The rest can come as a line of its own
- Pass `limit=sys.maxsize` where lines have no bound
- At the end of the stream `readline` returns the rest without a newline. The protocol says whether that is a frame or a cut one
- Records that share a stream with diagnostics start with a prefix no text line has. Lines without it stay diagnostics
- Keep reading after a frame you cannot decode, as the child still waits for its pipes
- `write` queues. `drain` waits until the queue is short, so bytes can remain when it returns

### [06.2]-[SESSIONS]

Workers and the engine exchange messages in both directions for as long as the child lives. One loop owns the output and starts a task per message, and all of them write to the input.

- `write` queues a whole frame and never waits, so frames of different tasks stay apart, and a callback or an `__exit__` can send one
- Keep reading while handlers run, as they wait for replies that only the reader delivers
- `write` raises nothing for a child that ended. The end of its output tells, so fail every request that still waits there
- End in order: ask for the shutdown, let handlers send their last frames, read until the child confirms, close the input and wait for it

## [07]-[SOURCE_POSITIONS]

Diagnostics point at the expression an author wrote, so builders keep the frame's code object and `f_lasti`, the offset of the call in it. Both are details of CPython.

```python
import ast
import linecache
from types import FrameType


def call_of(frame: FrameType, /) -> ast.Call | None:
    code = frame.f_code
    _, line, _, column = (*code.co_positions(),)[frame.f_lasti // 2]
    calls = (node for node in ast.walk(ast.parse("".join(linecache.getlines(code.co_filename)))) if isinstance(node, ast.Call))
    return next((call for call in calls if (call.end_lineno, call.end_col_offset) == (line, column)), None)
```

[`co_positions`](https://docs.python.org/3.15/reference/datamodel.html#codeobject.co_positions) has one entry for every pair of bytes in the bytecode, with first line, last line, first column and last column. Every call ends at a place of its own, so the end finds its syntax node among all calls of a line.

- Columns count UTF-8 bytes from zero, and lines count from one. Take text with `ast.get_source_segment`, as slicing a `str` by them cuts wrong
- Columns are `None` under `-X no_debug_ranges`. The line remains
- `sys._getframe(1)` is the nearest Python function. Any wrapper, `lambda` or generator expression between author and builder takes its place
- List, set and dictionary comprehensions run in the frame around them, and `map` and `partial` add none
- Keep the code object and the offset, never the frame, which keeps all locals of the author alive

### [07.1]-[AUTHORED_MODULES]

- Enter the module in `sys.modules` before `exec`, with `__file__` set, so that its classes can be pickled and its folder found
- Compile with the real path. Tracebacks, `linecache` and positions all read it
- Remove the evaluator's own entries from a traceback by moving `tb_next`, and pass the rest to `sys.excepthook`, which the author may have replaced
- Let `SystemExit` pass. It is no `Exception`, and its status is the author's
- `sys.dont_write_bytecode = True` keeps `__pycache__` out of the author's folders
- Resolve paths before the author's code runs. It can change the working directory
- `sys.addaudithook` sees each `open`, `os.listdir` and `import` before it happens, a missing file included, and stays until the process ends
- Python announces no `stat`, so `exists()` on an absent path leaves no trace. What a hook raises, the author's call raises

## [08]-[LINTS]

`ruff` runs all its rules, with the exceptions of the shared configuration and the root `pyproject.toml`. These have a better answer here than the one that comes to mind first:

| [INDEX] | [RULE]                                 | [REFUSED]                       | [FORM]                                       |
| :-----: | :------------------------------------- | :------------------------------ | :------------------------------------------- |
|  [01]   | `import-outside-top-level`             | `import` inside a function      | `lazy` at the top                            |
|  [02]   | `asyncio-dangling-task`                | `create_task` without a reader  | Task group                                   |
|  [03]   | `async-function-with-timeout`          | `timeout` of an `async def`     | `asyncio.timeout` in the caller              |
|  [04]   | `blocking-path-call-in-async-function` | `Path.exists()` in a coroutine  | `asyncio.to_thread`, or the answer passed in |
|  [05]   | `private-member-access`                | `row._record` outside its class | Public name in a private module              |

- `case Row(_record=record)` passes `private-member-access`, though it reads the same attribute
- `timeout` stays a parameter where the operation hands it to another system, as a wait recorded in a database does
- Exceptions stand in `per-file-ignores`, for the one file whose work is what the rule forbids, as `exec` is for the evaluator
