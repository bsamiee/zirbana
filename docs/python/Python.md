# [PYTHON]

Python 3.15 is the minimum version in the [SDK manifest](../../sdks/python/zirbana/pyproject.toml). Keep every module a client imports compatible with that version. Each app selects its own interpreter through its [build inputs](../design/builds.md#01-sources).

Use [SDK architecture](../architecture/Python.md) for packages and generated files and [functional Python](../functional/Python.md) for decisions and effects.

## [01]-[IMPORTS]

Python puts a module in `sys.modules` before running its body. During an import cycle, another module can see the partial namespace. Put shared declarations in a module that either caller can import independently.

By default, [lazy imports](https://docs.python.org/3.15/reference/simple_stmts.html#the-import-statement) defer loading until code reads an imported name. In [jobs.py][jobs], callers can import the handler types without installing Psycopg. Sending a message requires the driver.

- Write `lazy import module` or `lazy from module import Name` at module scope, outside functions, classes and `try` statements
- With `lazy from`, reading one name can leave the other names unresolved
- Base classes, decorators, ordinary defaults and module constants read their inputs during import
- Reading annotations can trigger a lazy import and raise `ImportError` for a missing dependency
- Keep process-wide import policy with the program that owns startup

Use [`importlib.metadata`](https://docs.python.org/3.15/library/importlib.metadata.html) for the installed distribution. Its file list can be missing. Resolve recorded files with `PackagePath.locate()`. A distribution can put a script outside the package folder.

## [02]-[EVALUATION]

Python evaluates expressions from left to right. The timing of a read matters when a callback, an iterator or a second task can change the value.

- Defaults evaluate once per function definition. Use a dataclass `default_factory` for a fresh value at each construction
- Chained comparisons stop at the first false comparison. In `low <= read() < high`, Python calls `read` once
- Closures look up captured variables at call time. Bind the current value with `partial` when each callback needs its own key
- Generator expressions evaluate the first iterable immediately. Later expressions can fail after the enclosing function returns
- Within a class body, a comprehension can read class names in its outermost iterable. Its inner scope cannot resolve them as class attributes
- Assignment expressions in comprehensions bind names in the enclosing scope. Empty input can leave a name unbound

[Comprehension unpacking](https://docs.python.org/3.15/whatsnew/3.15.html) flattens one level. `[*rows for rows in pages]` collects the rows. `(*rows for rows in pages)` produces a generator. `{**fields for fields in layers}` keeps the last value for each key at the position of the first occurrence. Passing a key twice in a function call with `**` raises `TypeError`.

### [02.1]-[CALLS]

[Function tools](https://docs.python.org/3.15/library/functools.html) change which arguments reach a callable and when its body runs.

- `partial` binds positional arguments from the left. A `Placeholder` leaves a positional slot for a later call
- For an instance method, `partialmethod` binds the receiver before the supplied arguments
- `wraps` sets `__wrapped__` for inspection. At runtime the wrapper's own signature governs argument binding
- `singledispatch` selects an implementation by the first argument's runtime class. Register `list` for lists of any element type
- Caches retain arguments (including the instance for a method) and results. Concurrent misses for the same key can each call the function
- Caching an async function would reuse the coroutine itself. A coroutine object can complete only once

### [02.2]-[PATTERNS]

[Patterns](https://docs.python.org/3.15/reference/compound_stmts.html#the-match-statement) run in source order. A matching pattern binds names before its guard runs. Read the bindings in the selected case, since a failed match can leave some names assigned.

- In `case name:`, Python binds the value to `name`. The wildcard `_` matches without binding
- Dotted names compare by equality. Python matches `None`, `True` and `False` by identity
- `case int()` accepts booleans. Match `bool()` first when booleans need their own case
- Mapping patterns allow extra keys. They use `get(key, default)` so a missing key in a `defaultdict` stays absent
- Sequence patterns exclude `str`, `bytes` and `bytearray`. In `[first, *rest]`, Python binds `rest` to a list of the remaining items
- Class patterns use `isinstance` and attribute reads. Properties and descriptors can run during the match
- Alternatives joined by `|` must bind the same names. A guard applies after one alternative matches

## [03]-[TYPES]

Type checkers use the [typing specification](https://typing.python.org/en/latest/spec/index.html) to decide which values a call or assignment accepts. Annotations alone leave runtime values unchanged.

### [03.1]-[PARAMETERS]

Use a type parameter for a relationship between inputs and outputs. In [`Engine.invoke`][engine], `Operation[Input, Output]` fixes the argument type and the type in `OperationResult[Output]`. The generated [`Operation`][models] keeps its input invariant and its output covariant. A caller can accept an operation with a more specific output while still requiring the same input type.

| [INDEX] | [RELATION]                          | [FORM]                                                   |
| :-----: | :---------------------------------- | :------------------------------------------------------- |
|  [01]   | Constrain a type to listed choices  | `[T: (str, bytes)]`, subclasses promote to a listed type |
|  [02]   | Preserve a subtype                  | `[T: Base]` with a parameter and return type of `T`      |
|  [03]   | Callable with positional arguments  | `Callable[[Key, Value], Result]`                         |
|  [04]   | Preserve names and parameter kinds  | `[**P, R]` with `Callable[P, R]`                         |
|  [05]   | Preserve a positional type sequence | `[*Ts]` with `tuple[*Ts]`                                |
|  [06]   | Callback with required keywords     | `Protocol` defining `__call__` with those keywords       |
|  [07]   | Share keywords across functions     | `**options: Unpack[Options]` for a `TypedDict`           |
|  [08]   | Class that creates instances        | `type[T]`                                                |
|  [09]   | Type expression including a union   | `TypeForm[T]`                                            |

Overloads relate arguments to return types. Both signatures of [`send`][jobs] share one implementation. It returns a receipt for a synchronous connection and a coroutine for an asynchronous connection.

Protocols describe the members a caller uses. Classes can satisfy a protocol without inheriting from it.

- Mark a protocol member as a property when consumers read it and never assign to it
- With a `runtime_checkable` protocol, `isinstance` checks for members but cannot establish method signatures or type arguments
- `Sequence[T]` and `Mapping[K, T]` allow a narrower element or value type. Writable lists and dictionaries are invariant in those types
- `class Job[Message = object]` sets the default payload type to `object` when callers write `Job` without a type argument

### [03.2]-[DICTIONARIES]

[`TypedDict`](https://docs.python.org/3.15/library/typing.html#typing.TypedDict) describes ordinary dictionaries with known keys. Use class syntax for legal field names. Functional syntax also accepts a wire key such as `"class"` in [`Failure`][models].

- `total=False` makes fields declared in that body optional. `Required` and `NotRequired` override presence per field
- `ReadOnly` limits writes through that type. The same object may have other readers and writers
- `closed=True` excludes unlisted keys from the type. `extra_items=T` describes additional keys of a given type
- Passing a `TypedDict` class or a parameterized type such as `list[str]` as the second argument to `isinstance` raises `TypeError`
- `cast` returns the same object. Decode external data or inspect its fields before relying on the declared type

### [03.3]-[NARROWING]

[`TypeIs`](https://docs.python.org/3.15/library/typing.html#typing.TypeIs) describes a predicate that recognizes every member of a narrower type and rejects every other value in the input type. The checker narrows both branches.

```python
from typing import TypeIs
from zirbana.operations import Progress, ProgressRunEvent


def is_run_event(event: Progress, /) -> TypeIs[ProgressRunEvent]:
    return event["kind"] == "runEvent"
```

Within `Progress`, the other variants have a different `kind`. A predicate that also requires a particular run ID can reject a real `ProgressRunEvent`. Use a separate filter for the ID. Use `TypeGuard` when only a positive answer establishes the type.

### [03.4]-[ANNOTATIONS]

Python defers evaluation of annotations by default. [`annotationlib.get_annotations`](https://docs.python.org/3.15/library/annotationlib.html) reads a single object's annotations. Choose the format by what the reader can accept.

| [INDEX] | [FORMAT]            | [RESULT]                                                            |
| :-----: | :------------------ | :------------------------------------------------------------------ |
|  [01]   | `Format.VALUE`      | Evaluated objects, with a possible `NameError` for unresolved names |
|  [02]   | `Format.FORWARDREF` | Evaluated objects and `ForwardRef` values for unresolved names      |
|  [03]   | `Format.STRING`     | Approximate source spelling for display                             |

Use `typing.get_type_hints(cls, include_extras=True)` for inherited class annotations with metadata. Omitting `include_extras` strips qualifiers such as `Annotated`.

For a [generated connection](../architecture/Python.md#041-messages) such as `QueueReceiver[ReceiptsMessage]`, [`typing.get_origin`](https://docs.python.org/3.15/library/typing.html#typing.get_origin) returns `QueueReceiver` and `typing.get_args` returns `(ReceiptsMessage,)`. The [app decoder][reader] constructs the connection from the origin class. [`dataclasses.fields`](https://docs.python.org/3.15/library/dataclasses.html#class-variables) excludes the queue's `ClassVar` role, so the decoder needs no environment variable for it.

[Generated connection classes](../../crates/definition/configuration/python.rs) declare `_message` under `TYPE_CHECKING` to match the [SDK protocol][jobs]. Using the payload type for both the argument and the return value keeps the type parameter invariant. At runtime the connection has no such method.

`type Port = int` creates a type alias whose `__value__` resolves lazily. Type checkers treat a port as an integer. At runtime the decoder can use `Port` and `int` as distinct dictionary keys to select different parsers. Use `int` in `isinstance` because the alias is not a class. To distinguish values during type checking, use `NewType`. Its constructor returns the argument unchanged.

## [04]-[OBJECTS]

For ordinary instance lookup, a data descriptor with a getter takes priority over the instance dictionary. The dictionary takes priority over methods and plain class attributes. A lookup that raises `AttributeError` can call `__getattr__`. Implicit operations such as `len(value)` look up the corresponding special method on the type.

- `__set_name__` receives the owner and attribute name during class creation, before the parent's `__init_subclass__` hook
- Class decorators then apply from the bottom up. [`dataclass(slots=True)`](https://docs.python.org/3.15/library/dataclasses.html) returns a new class
- `cached_property` needs an instance dictionary. Slotted dataclasses can support weak references with `weakref_slot=True`
- Keyword-only dataclass fields stay out of `__match_args__`. Read them by name in class patterns
- `field(repr=False)` omits a field from the generated representation. Serialization and explicit attribute reads still see it
- Classes that define `__eq__` alone normally become unhashable. Keys need stable hashes and equality while a mapping holds them

### [04.1]-[MAPPINGS]

Choose a [mapping](https://docs.python.org/3.15/library/stdtypes.html) according to which changes readers should see. Use `dict` for mutable data and `frozendict` to keep the current associations. Python can hash a `frozendict` when all its keys and values are hashable. Use `MappingProxyType` for a read-only view that reflects changes to the original mapping.

Each call to [`sentinel`](https://docs.python.org/3.15/library/functions.html#sentinel) creates a distinct object even when the name stays the same. Define `MISSING = sentinel("MISSING")` once and compare by identity with `is MISSING`.

## [05]-[SOURCE_POSITIONS]

For each builder call, the [evaluator][evaluation] uses the recorded instruction offset to find the call's position in the caller's code object. It matches the end line and column to a syntax node, even when calls share a line. This lookup depends on CPython.

- [`co_positions()`](https://docs.python.org/3.15/reference/datamodel.html#codeobject.co_positions) yields one position per code unit
- Each position lists the start line, end line, start column and end column. Some parts can be `None` without debug ranges
- [Syntax nodes](https://docs.python.org/3.15/library/ast.html#ast.AST) number lines from one. Columns are zero-based UTF-8 byte offsets
- End columns point just past the last byte. Using byte offsets to slice a `str` can select the wrong text after a non-ASCII character
- Use `ast.get_source_segment(source, node)` to extract the text. It returns `None` when the node lacks location data

Literal dictionary keys can identify the expression that supplied each field. In a list such as `[first, *items, last]`, the index of `last` depends on how many values `items` yields. The evaluator stops assigning indices at the first starred expression.

## [06]-[ITERATION_AND_RELEASE]

Calling `iter` on an iterator returns the same object at its current position. Iterating over a generator again resumes where it stopped. [`itertools`](https://docs.python.org/3.15/library/itertools.html) documents how much each operation consumes.

- `groupby` groups adjacent keys. Advancing the outer iterator also advances the source of the current group
- `tee` can retain every item between the fastest and slowest consumers
- `batched` allows a short final batch by default. `strict=True` raises when the final batch is short
- `zip` and `map` stop at the shortest input by default. With `strict=True` a length mismatch raises when iteration reaches it
- `yield from` forwards yielded values and gives the delegating generator the subgenerator's return value
- Use `return` to finish a generator. Python turns a `StopIteration` that escapes the generator body into a `RuntimeError`

### [06.1]-[SCOPES]

Generators keep their active scopes open while suspended at `yield`. Use `closing` or `aclosing` from [`contextlib`](https://docs.python.org/3.15/library/contextlib.html) to release resources before the caller continues after an early exit.

- Generators under `@contextmanager` yield once. Exceptions from the `with` body reach the generator at that `yield`
- Re-raise a caught exception to propagate it. Returning normally from its handler suppresses it
- `ExitStack` unwinds registrations in reverse. `pop_all()` transfers them to another stack without running them
- `AsyncExitStack` can mix synchronous and asynchronous release. Await `aclose()` when managing the stack directly
- `raise error from cause` records the underlying exception. `add_note` adds context without changing the exception's type
- Use `except OSError, ValueError:` for a shared handler. With a binding, write `except (OSError, ValueError) as error:`
- Python clears the name bound by `except` at the end of the handler. Return the needed facts before leaving the block
- Control flow that leaves a `finally` block can discard an active exception

## [07]-[TASKS]

Each [`asyncio` task](https://docs.python.org/3.15/library/asyncio-task.html) runs its coroutine until the coroutine suspends or finishes. Awaiting a ready result can let the coroutine continue in the same turn. With `eager_start=True`, the coroutine can start and finish inside the call to `create_task`.

- Keep a reference to each task until its outcome has an owner. The event loop keeps weak references
- [Future callbacks](https://docs.python.org/3.15/library/asyncio-future.html) run through the loop even when the future is already done
- New tasks normally copy the current context. Bindings in the copy can still refer to shared mutable objects
- [`with variable.set(value)`](https://docs.python.org/3.15/library/contextvars.html) restores the previous binding on exit
- `asyncio.to_thread` copies the context into a thread. Cancelling the await cannot stop a function already running there

### [07.1]-[COMPLETION]

Choose how to wait for tasks based on which results the caller needs and what should happen to other tasks when one fails.

| [INDEX] | [OPERATION]                           | [BEHAVIOR]                                                           |
| :-----: | :------------------------------------ | :------------------------------------------------------------------- |
|  [01]   | `TaskGroup`                           | Waits at scope exit and cancels peers on a non-cancellation failure  |
|  [02]   | `gather`                              | Preserves input order on success, propagates the first exception     |
|  [03]   | `gather(..., return_exceptions=True)` | Collects failures alongside results                                  |
|  [04]   | `wait`                                | Returns done and pending sets, leaves pending tasks alive on timeout |
|  [05]   | `async for task in as_completed(...)` | Yields supplied tasks and futures as they finish                     |

With default `gather`, another task can still finish after one raises. A task group waits for cleanup and can raise an exception group. `except*` handles matching exceptions within the group and propagates the rest. `KeyboardInterrupt` and `SystemExit` receive special treatment and can propagate directly.

### [07.2]-[CANCELLATION]

`Task.cancel()` requests cancellation. The coroutine can receive `CancelledError` at suspension and run cleanup. The exception derives from `BaseException`. Another cancellation can interrupt an await during cleanup.

- `task.cancelling()` counts outstanding requests. `task.cancelled()` describes a finished task that propagated cancellation
- `asyncio.timeout_at` takes a deadline on the event loop's clock. Catch its `TimeoutError` outside the context
- `shield` protects the inner awaitable from cancellation through the caller. The caller can still receive `CancelledError`
- `TaskGroup.cancel()` requests cancellation of the `async with` body and the group's remaining tasks
- Keep loop objects on their owning loop. Use `loop.call_soon_threadsafe` to request work from another thread

[Workers][jobs] store the current attempt and parent request in a `ContextVar`. Tasks created inside a step inherit that binding. Await those tasks before leaving the step so their requests finish while the parent is active.

Only the main thread of the main interpreter can install a [signal handler](https://docs.python.org/3.15/library/signal.html). The SDK's [termination handler](../../sdks/python/zirbana/python/zirbana/_termination.py) schedules each registered worker's stop request on the loop that owns its event. When the program handles `SIGTERM` itself or runs workers outside the main thread, pass an `asyncio.Event` as `shutdown` and set it on that loop.

## [08]-[PROCESSES_AND_STREAMS]

[`Popen`](https://docs.python.org/3.15/library/subprocess.html) and [`asyncio.subprocess.Process`](https://docs.python.org/3.15/library/asyncio-subprocess.html) can both block a child if the parent waits while a pipe fills. `communicate()` handles both output pipes and buffers the result in memory. Read streams concurrently for live or unbounded output.

- `Popen.communicate(timeout=...)` can raise `TimeoutExpired` while the child continues. Finish communication after requesting termination
- Set a deadline for asynchronous reads with `asyncio.timeout_at`. Cancelling a reader alone leaves the child running
- Process exit and pipe EOF can arrive separately. A descendant can keep an inherited descriptor open
- On POSIX a negative return code identifies the signal that ended the child. Keep the signal distinct from an ordinary exit status

### [08.1]-[FRAMING]

[Stream readers](https://docs.python.org/3.15/library/asyncio-stream.html) return bytes. One read can end in the middle of a character or line, or span message boundaries. At EOF, `readline()` returns any remaining bytes even without a final newline.

[`Engine.invoke`][engine] reads the final reply from standard output while draining standard error. With `on_progress`, it reads standard error line by line. It recognizes progress records by their protocol prefix and keeps other lines as diagnostics. At EOF, the callback can receive a complete record without a final newline.

Once the SDK knows the run, each `runEvent` must identify that run and supply the next sequence number. If the SDK cannot decode a record or detects a different run or a gap, it stops calling `on_progress` for that invocation. It keeps draining both streams so the caller can still receive the final reply. See [interrupted calls](../functional/Python.md#041-interrupted_calls) for recovery.

- Choose framing from the protocol. Accumulate incomplete lines as bytes, then decode each complete record
- `readuntil` can raise `LimitOverrunError` and leave the bytes buffered. Another read with the same limit can fail again
- `write` can queue data. `drain` waits for flow control and can return while bytes remain queued
- Pass immutable bytes when the caller will reuse a buffer. A live `memoryview` can keep a `bytearray` from resizing
- [`bytearray.take_bytes()`][take] returns all bytes and empties the buffer. Taking only a prefix requires a copy

### [08.2]-[JSON]

Python's [JSON codec](https://docs.python.org/3.15/library/json.html) writes no separators between successive documents. The [worker protocol][jobs] requires a newline after every message, including the last.

- JSON object names are text. Converting integer keys to text can collapse distinct Python keys
- By default, the decoder keeps the last value for each name. Use `object_pairs_hook` to inspect the original pairs
- `allow_nan=False` rejects nonfinite floats on write. `parse_constant` handles the decoder's nonstandard numeric tokens
- Tuples return as lists after a JSON round trip. A class instance needs an explicit wire representation
- UTF-8 is the default text encoding in Python 3.15. Keep the encoding explicit where a protocol specifies it

### [08.3]-[TEXT]

Text equality compares code points. Apply normalization or case folding only where the identifier's contract calls for it. A source name, a document key and a database identifier can have different rules for equality.

- In `text = "e\u0301"`, the letter and accent form one visible character. `len(text)` counts 2 code points and `len(text.encode())` counts 3 bytes
- `int` accepts decimal digits from many scripts. The [app decoder][reader] uses `[0-9]` to restrict its numeric grammar to ASCII
- F-strings format values immediately. [Template strings](https://docs.python.org/3.15/library/string.templatelib.html) keep values for a renderer
- Each interpolation stores the expression text, conversion and format specification. Mutable inputs remain shared

## [09]-[MEASUREMENT]

Measure the process that owns the work. Time that Python spends waiting for an engine reply can include engine startup, an external operation and the time a callback spends handling progress.

- [`profiling.sampling`](https://docs.python.org/3.15/library/profiling.sampling.html) follows await chains with `--async-aware`
- [`asyncio.capture_call_graph`](https://docs.python.org/3.15/library/asyncio-graph.html) follows the callers waiting for a future
- [`tracemalloc`](https://docs.python.org/3.15/library/tracemalloc.html) compares snapshots of live allocations that Python traced
- [`dis.dis`](https://docs.python.org/3.15/library/dis.html) can show CPython's specialized bytecode with `adaptive=True`

To explain retained Python memory, compare snapshots at equivalent points in a worker's lifetime. A snapshot taken while a batch is active includes the tasks, delivery payloads and outstanding replies for that batch. The child's memory belongs to a separate process.

[engine]: ../../sdks/python/zirbana/python/zirbana/engine.py
[evaluation]: ../../sdks/python/zirbana/python/zirbana/evaluation.py
[jobs]: ../../sdks/python/zirbana/python/zirbana/jobs.py
[models]: ../../sdks/python/zirbana/python/zirbana/operations.py
[reader]: ../../crates/definition/configuration/python/reading.py
[take]: https://docs.python.org/3.15/builtins/stdtypes.html#bytearray.take_bytes
