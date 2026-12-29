# [FUNCTIONAL_PYTHON]

Shape a function as a calculation from values to a value. Keep reading, waiting and release in the operation that owns the resource. Every form here comes from the language and its standard library, and `ty` accepts it with all rules as errors.

[Functional programming](../quality/Functional.md) has the rules all languages share. Use [Python](../python/Python.md) for what the language and runtime do, and [architecture](../architecture/Python.md) for modules and generated files.

| [INDEX] | [CODE]                                            | [INTERPRETER]        |
| :-----: | :------------------------------------------------ | :------------------- |
|  [01]   | SDK, its tests and the definitions that import it | Python 3.15 or later |
|  [02]   | Module generated into an app, and its template    | Python 3.13 or later |

Generated modules use the syntax of Python 3.13, whose type parameters take defaults. Write the older form in their templates:

| [INDEX] | [SDK]                               | [GENERATED_MODULE]                                      |
| :-----: | :---------------------------------- | :------------------------------------------------------ |
|  [01]   | `(*parts(row) for row in rows)`     | `(part for row in rows for part in parts(row))`         |
|  [02]   | `frozendict(values)`                | `MappingProxyType(dict(values))`, which has no hash     |
|  [03]   | `sentinel("KEEP")`                  | `Enum` with one member                                  |
|  [04]   | `except KeyError, ValueError:`      | `except (KeyError, ValueError):`                        |
|  [05]   | `TypeForm[T]`                       | `type[T]` for classes, `Any` for other type expressions |
|  [06]   | Annotation that names a later class | Class declared first, or the annotation in quotes       |
|  [07]   | `lazy from package import name`     | Standard library alone, imported eagerly                |

`closed=True`, `t"..."`, `array_hook=`, `with variable.set(value)` and `group.cancel()` are for the SDK alone.

## [01]-[SHAPES]

Decide what a value is where it enters, and give it a type that only valid values can have. Later code asks the value and never takes its text or keys apart again.

```python
from dataclasses import dataclass
from typing import override, Self


@dataclass(frozen=True, slots=True)
class Address:
    parts: tuple[tuple[str, str], ...]

    def __post_init__(self) -> None:
        if not self.parts or not all(kind and name for kind, name in self.parts):
            raise ValueError(f"`{self}` is no address, as `app:shop/queue:receipts` is")

    @override
    def __str__(self) -> str:
        return "/".join(map(":".join, self.parts))

    @classmethod
    def parse(cls, text: str, /) -> Self:
        return cls(tuple((kind, name) for part in text.split("/") for kind, _, name in (part.partition(":"),)))

    def contains(self, other: Address, /) -> bool:
        return other.parts[: len(self.parts)] == self.parts
```

`Address.parse("app:shop")` contains `app:shop/queue:receipts` and not `app:shopping`, which `text.startswith("app:shop")` confuses. Parsing, construction and `copy.replace` all pass the check in `__post_init__`.

| [INDEX] | [VALUE]                                     | [FORM]                                                                       |
| :-----: | :------------------------------------------ | :--------------------------------------------------------------------------- |
|  [01]   | Fields that change together                 | Frozen dataclass with slots, `kw_only=True` where position explains nothing  |
|  [02]   | Alternatives with different fields          | One record per case, joined as `type Outcome[T] = Applied[T] \| Unknown`     |
|  [03]   | Alternative without fields                  | `Literal` in the same union                                                  |
|  [04]   | Closed set whose members have facts         | `Enum` with the facts as attributes of its members                           |
|  [05]   | Values that are present together or not     | One record behind a single `T \| None`                                       |
|  [06]   | JSON object at a boundary                   | `TypedDict` with the keys of the document                                    |
|  [07]   | Keywords that functions share               | `TypedDict` with `closed=True`, taken as `**options: Unpack[Options]`        |
|  [08]   | Mapping that is stored, hashed or a default | `frozendict`                                                                 |
|  [09]   | Omitted argument beside a meaningful `None` | `KEEP = sentinel("KEEP")`, annotated `str \| None \| KEEP`, tested with `is` |
|  [10]   | ID that must not pass for another ID        | `NewType("JobId", str)`, as `type JobId = str` accepts any text              |
|  [11]   | Object of an app or a library               | `Protocol` of the members the code reads, as properties                      |

- Read booleans that conditions combine (`is_started and not is_finished`) as the fields of a missing union
- Put an operation on the record that has its inputs. A transition returns `copy.replace(self, ...)`, whose keywords `ty` checks
- Give a record that varies in one field a type parameter for it (`Applied[Result]`), in place of `Any` or one class per type
- Freeze the contents of a frozen record too. Take a caller's mapping as `frozendict(values)` when it must stay the same across an `await`
- Keep durations as `timedelta` and instants as aware `datetime`. Convert them where a message is written

## [02]-[FUNCTIONS]

Give a function the values it reads, and give it as a function whatever its callers do differently. A parameter that says which caller is calling makes the body decide the same thing at every step.

```python
from collections.abc import Awaitable, Callable
from contextlib import AbstractAsyncContextManager, AsyncExitStack
from typing import Protocol


class Transactional(Protocol):
    def transaction(self) -> AbstractAsyncContextManager[object, bool | None]: ...


async def commit[Connection: Transactional, Value](connection: Connection, work: Callable[[Connection], Awaitable[Value]], recover: Callable[[], Awaitable[Value | None]], /) -> Value:
    async with AsyncExitStack[bool | None]() as scope:
        await scope.enter_async_context(connection.transaction())
        value = await work(connection)
        end = scope.pop_all()
    try:
        await end.aclose()
    except Exception:
        if (recorded := await recover()) is None:
            raise
        return recorded
    return value
```

Steps and the end of a job differ in what they write and in how they look up a lost commit, so each passes both as functions. With `step: Step | None` in their place, the body tests for `None` at both points. The bound names what the body calls, and `work` still receives the connection type of the app.

Work and commit are separate phases, because their failures mean different things. One before `pop_all` rolls back and leaves the function. Only a failed commit reaches `recover`, as the server can commit and lose the reply. The failure leaves when `recover` finds no record.

- Take the subject by position (`/`) and choices by keyword (`*`). State a default only where its meaning is defined
- Replace a `bool` or mode parameter with the value or function it selects. Split a function whose flag selects unrelated bodies
- Pass work that may not run as a function that starts it. A step that finds its record never calls it
- Bind values known now with `partial`, which `ty` checks, though it refuses `Placeholder`. A `lambda` made in a loop sees the last item
- Pass a typed `def` or a method to `reduce` and `accumulate`. With a `lambda` the result is `Unknown`
- Pass methods as they are (`map(str.strip, lines)`). `attrgetter` and `itemgetter` return `Any`, and a `lambda` keeps the type of the field
- Write a test that selects a type as a `TypeIs` predicate. `filter(is_run_event, events)` then yields run events without a cast
- Overload a function only where an argument decides the return type
- Compute a statement and its parameters once for blocking and async callers. Each kind needs one line that runs them
- Nest a function to capture what its callers cannot pass. One that captures nothing belongs at module level

## [03]-[BRANCHING]

Look for the operation that already makes the choice. Branch where cases do different things, once, in the place where all inputs of the decision meet.

```python
from dataclasses import dataclass
from typing import Literal


@dataclass(frozen=True, slots=True)
class Queued:
    attempt: int = 0


@dataclass(frozen=True, slots=True)
class Running:
    worker: str
    attempt: int


@dataclass(frozen=True, slots=True)
class Finished:
    outcome: Literal["succeeded", "failed", "cancelled"]


@dataclass(frozen=True, slots=True)
class Claim:
    worker: str


type Run = Queued | Running | Finished
type Event = Claim | Finished | Literal["cancel"]


def advance(run: Run, event: Event, /) -> Run:
    match run, event:
        case (Finished(), _) | (Running(), "cancel"):
            return run
        case Queued(), "cancel":
            return Finished("cancelled")
        case Queued(attempt) | Running(attempt=attempt), Claim(worker):
            return Running(worker, attempt + 1)
        case _, Finished():
            return event
```

Run and event decide together, so one subject holds both. Cancelling a running run changes nothing until its worker reports the end. `ty` checks that the arms cover every pair, and reports this `match` when either union gains a case.

| [INDEX] | [CHOICE]                        | [OPERATION]                                                       |
| :-----: | :------------------------------ | :---------------------------------------------------------------- |
|  [01]   | Value or a constant for absence | `mapping.get(key, 0)`, `max(rows, default=None)`                  |
|  [02]   | First candidate that qualifies  | `next(filter(Path.is_file, candidates), None)`                    |
|  [03]   | Value within limits             | `min(max(value, low), high)`                                      |
|  [04]   | Band that contains a number     | `BANDS[bisect(LIMITS, value)]`                                    |
|  [05]   | One value per literal           | `Enum` attribute, or a `frozendict` read by key                   |
|  [06]   | Value by a condition            | Conditional expression                                            |
|  [07]   | Cases with their own fields     | `match`                                                           |
|  [08]   | Optional limit                  | `None` passed on, as `asyncio.timeout` and `subprocess` accept it |
|  [09]   | Optional scope                  | `scope if scope is not None else nullcontext(value)`              |

- Name every case of a union this repository owns. `case _` also answers for the case a later change adds
- End a match on text or JSON from outside with a `case _` that raises with the value
- Match decoded JSON by its fields (`{"kind": "run", "id": str(run)}`). The pattern tests keys and types and narrows a `TypedDict` union
- Use a guard for what a pattern cannot say, without effects. Bind what the arm reads there (`if (left := limit - count) >= 0`)
- Test `is None` where `0`, `""`, an empty collection or a zero `timedelta` is a value. `value or default` replaces all of them
- Write `None if rows is None else build(rows)`. `rows and build(rows)` returns the empty `rows` itself. No rule of `ty` reports either form
- State an expected count by unpacking (`(only,) = rows`), or match `[only]`, `[]` and `rows` when each count has its own answer

## [04]-[ITERATION]

Take the operation that is named for the result. Loops that fill a collection, search one or carry a value between items each have one.

```python
from collections.abc import Iterator

type Json = bool | int | float | str | list[Json] | dict[str, Json] | None
type Path = tuple[str | int, ...]


def leaves(value: Json, path: Path = (), /) -> Iterator[tuple[Path, Json]]:
    match value:
        case dict() if value:
            rows = value.items()
        case list() if value:
            rows = enumerate(value)
        case _:
            return iter([(path, value)])
    return (*leaves(row, (*path, key)) for key, row in rows)
```

Objects and lists differ only in how they number their children. The arms bind that difference, and one expression recurses for both. Empty collections are leaves too, so every value of a document has a path, and `dict(leaves(document))` finds a value by it.

| [INDEX] | [RESULT]                          | [OPERATION]                                                                |
| :-----: | :-------------------------------- | :------------------------------------------------------------------------- |
|  [01]   | First value a function produces   | `next((value for row in rows if (value := read(row)) is not None), None)`  |
|  [02]   | Best candidate                    | `min(rows, key=rank, default=None)`, with a tie-breaker in the rank        |
|  [03]   | Newest row of each key            | `{row.key: row for row in sorted(rows, key=lambda row: row.at)}`           |
|  [04]   | Unique values in their order      | `tuple(dict.fromkeys(values))`                                             |
|  [05]   | Rows grouped by key               | `{key: [*group] for key, group in groupby(sorted(rows, key=by), key=by)}`  |
|  [06]   | Pages or layers joined            | `[*page.events for page in pages]`, `{**layer for layer in layers}`        |
|  [07]   | Rows up to the first that fails   | `takewhile(accepts, rows)`                                                 |
|  [08]   | Last state, or each state         | `reduce(advance, events, run)`, `accumulate(events, advance, initial=run)` |
|  [09]   | Neighbors, or fixed-size batches  | `pairwise(rows)`, `batched(rows, size)`                                    |
|  [10]   | Reads until the stream ends       | `iter(partial(stream.read, size), b"")`                                    |
|  [11]   | Dependencies before their readers | `TopologicalSorter(needs).static_order()`                                  |

- Group in one pass with `groups.setdefault(key, []).append(row)` when keys have no order, as enum members, records and `None` have none
- Pair rows with the number they should have to find a gap (`enumerate(events, after + 1)`), and stop there with `takewhile`
- Index a collection once when more than one item looks into it. A `next(...)` per item reads it from the start each time
- Bind a shared intermediate in the comprehension, with a walrus in its filter or with `for head, tail in (split(row),)`
- Build a collection in one pass and freeze it at the end. `frozen | {key: value}` per item copies all earlier entries

## [05]-[FAILURE]

Decide who acts on a failure. Callers that go on with it get a value to match. Callers that can only stop get an exception with the fields that recovery reads.

```python
from collections.abc import Callable, Mapping
from dataclasses import dataclass


@dataclass(frozen=True, slots=True)
class Refusal:
    reasons: tuple[str, ...]


@dataclass(frozen=True, slots=True, kw_only=True)
class Database:
    host: str
    port: int


def setting[Value](name: str, parse: Callable[[str], Value], values: Mapping[str, str], /) -> Value | Refusal:
    if (text := values.get(name)) is None:
        return Refusal((f"{name} is not set",))
    try:
        return parse(text)
    except ValueError as error:
        return Refusal((f"{name}: {error}",))


def database(values: Mapping[str, str], /) -> Database | Refusal:
    match setting("DB_HOST", str, values), setting("DB_PORT", int, values):
        case str(host), int(port):
            return Database(host=host, port=port)
        case settings:
            return Refusal(tuple(*setting.reasons for setting in settings if isinstance(setting, Refusal)))
```

Both settings are read before either is judged, so one attempt reports every fault. The first arm proves that all of them succeeded, and the second keeps the reasons in the order of the input. `try` holds the one call that can raise.

| [INDEX] | [CALLER]                                    | [FORM]                                                       |
| :-----: | :------------------------------------------ | :----------------------------------------------------------- |
|  [01]   | Chooses its next step by the outcome        | Case of the returned union                                   |
|  [02]   | Reports all faults of one input             | Refusals collected as above, raised once at the public entry |
|  [03]   | Stops, or recovers something that may exist | Exception with the subject and the identity to recover it by |
|  [04]   | Expects that there may be nothing           | `T \| None`, while a failed read still raises                |
|  [05]   | Runs independent tasks                      | `ExceptionGroup` of the task group, sorted with `except*`    |

- Declare an exception as `@dataclass(eq=False)` and write its sentence in `__str__`. Callers read its fields and never its text
- Leave it unfrozen, as `contextmanager` assigns `__traceback__`
- Assign its fields to `self.args` in `__post_init__` and leave out `kw_only=True`. Unpickling in another process calls the class with `args`
- Keep one call in `try` and continue after it. A flag that tells the handler how far the block came asks for phases, as `commit` has them
- Convert an exception where the call is made, with its subject (`raise LookupError(f"...") from error`)
- Use `from None` only when the cause repeats the message
- Return the typed value from a check. A check that returns nothing leaves its caller a `cast`
- Name the value, its place and what is accepted in a message. A plain `raise ValueError` tells the reader none of them
- Catch `BaseException` only to release something and raise again. `CancelledError` and `KeyboardInterrupt` pass through
- Raise a failed cleanup together with the first failure as a `BaseExceptionGroup`, or add it to that one with `add_note`

## [06]-[EFFECTS]

Separate the decision from the wait. A record says what follows from what it has seen, and a short driver waits, acts and hands the outcome back to it.

```python
from collections.abc import AsyncIterable, Awaitable, Callable
import copy
from dataclasses import dataclass


@dataclass(frozen=True, slots=True)
class Event:
    run: str
    sequence: int


@dataclass(frozen=True, slots=True)
class Position:
    run: str
    sequence: int = 0

    def after(self, event: Event, /) -> Position | None:
        return copy.replace(self, sequence=event.sequence) if event == Event(self.run, self.sequence + 1) else None


async def follow(events: AsyncIterable[Event], deliver: Callable[[Event], Awaitable[None]], position: Position, /) -> Position:
    async for event in events:
        if (following := position.after(event)) is None:
            break
        await deliver(event)
        position = following
    return position
```

`after` waits for nothing, so plain values test it. The driver rebinds one variable, and only once `deliver` returned. An event of another run or past a gap ends the loop at the last position that was delivered.

Loops that assign many locals and use `continue` are state machines without a type. Put the locals into one record, and turn each `continue` into a case.

### [06.1]-[TASKS]

Give concurrent work one owner that ends after all of it. This reads any number of keys with a fixed number of slots and returns the results in the order of the keys.

```python
from asyncio import Semaphore, TaskGroup
from collections.abc import Awaitable, Callable, Iterable


async def read_all[Key, Value](read: Callable[[Key], Awaitable[Value]], keys: Iterable[Key], /, *, slots: int) -> list[Value]:
    free = Semaphore(slots)

    async def bounded(key: Key) -> Value:
        async with free:
            return await read(key)

    async with TaskGroup() as group:
        tasks = [group.create_task(bounded(key)) for key in keys]
    return [task.result() for task in tasks]
```

- Return expected failures from `read` as values. An exception cancels the reads beside it
- Feed a bounded `Queue` to a fixed number of tasks when the input has no end, as this form creates a task per key
- End a group with `group.cancel()` once one answer is enough
- Match replies on a shared stream by ID. The caller stores a `Future` under it and removes it in `finally`
- Set such a future only while it is not `done()`, as its caller can be cancelled before the reply comes

### [06.2]-[STOPPING]

Requests to stop come more than once, and each asks for more. Answer the first by letting the work finish and the second by cancelling it, and return after neither before the work has ended.

```python
from asyncio import CancelledError, create_task, wait
from collections.abc import Callable, Coroutine


async def drain[Value](work: Coroutine[object, object, Value], stop: Callable[[], object], /) -> Value:
    serving, cancelled = create_task(work), None
    answers = iter((stop, serving.cancel))
    while not serving.done():
        try:
            await wait((serving,))
        except CancelledError as request:
            cancelled = request
            if (answer := next(answers, None)) is not None:
                answer()
    if cancelled is not None:
        raise cancelled from (None if serving.cancelled() else serving.exception())
    return serving.result()
```

`stop` asks the source to send nothing more, and `work` ends once its last handler has. A third request finds no answer left, so it does not interrupt the cleanup that the second one started. The caller still ends as cancelled, with a failure of the work as the cause.

- Let a signal or an event of the app call the same `stop`. Futures and events that tell other functions to stop are a second owner
- Give a drain its time limit in `stop`, as a `loop.call_later` that cancels what still runs
- Test for the cancellation before an effect that cannot be undone. Handlers of an app can catch it and go on

### [06.3]-[SCOPES]

Handlers of an app start tasks that no group of ours holds. Give the handler's run a record that each call enters and leaves, and bind it in a `ContextVar`, where all of those tasks find it.

```python
from asyncio import Event
from collections.abc import Awaitable, Callable, Generator
from contextlib import contextmanager
from contextvars import ContextVar
from dataclasses import dataclass, field


@dataclass(slots=True)
class Attempt:
    calls: int = 0
    idle: Event = field(default_factory=Event)

    async def run(self, handler: Callable[[], Awaitable[None]], /) -> None:
        try:
            with ATTEMPT.set(self), self.call():
                await handler()
        finally:
            await self.idle.wait()

    @contextmanager
    def call(self) -> Generator[None]:
        if self.idle.is_set():
            raise RuntimeError("The attempt has ended")
        self.calls += 1
        try:
            yield
        finally:
            self.calls -= 1
            if not self.calls:
                self.idle.set()


ATTEMPT: ContextVar[Attempt] = ContextVar("ATTEMPT")


async def step[Value](effect: Callable[[], Awaitable[Value]], /) -> Value:
    with ATTEMPT.get().call():
        return await effect()
```

Tasks copy the binding and share the record. `run` therefore ends after the last step, whichever task called it, and refuses a later one, whose result nobody would record.

- Bind the current step beside the attempt while its effect runs. Calls in the effect, and in tasks it starts, then know the step above them
- Count calls per `current_task()` in a `Counter` when the attempt has to cancel them, as a step inside a step runs in the same task
- Open a resource in the `with` statement that ends its use. Collect a number known only at run time in `ExitStack` or `AsyncExitStack`
- Hand resources over with `pop_all()` once every step that can fail has passed

## [07]-[DENSITY]

State a fact once and derive what follows from it. Types, field lists and tables can be read at run time, so code that spells them out again is a copy that can differ.

```python
import builtins
from collections.abc import Iterable
import types
import typing
from typing import Any, get_args, get_origin, get_type_hints, is_typeddict, TypeAliasType, TypeForm, TypeIs


def applied(parameters: tuple[Any, ...], arguments: tuple[Any, ...], forms: Iterable[Any], /) -> tuple[Any, ...]:
    row = types.GenericAlias(tuple, (*parameters, *forms))
    return get_args(row[arguments] if arguments else row)[len(parameters) :]


def conforms[Form](value: object, form: TypeForm[Form], /) -> TypeIs[Form]:
    origin: Any = get_origin(form) or form
    match origin, get_args(form), value:
        case TypeAliasType() as alias, arguments, _:
            (body,) = applied(alias.__type_params__, arguments, (alias.__value__,))
            return conforms(value, body)
        case typing.Literal, words, _:
            return any(type(value) is type(word) and value == word for word in words)
        case types.UnionType, options, _:
            return any(conforms(value, option) for option in options)
        case builtins.list, (item,), [*rows]:
            return all(conforms(row, item) for row in rows)
        case builtins.dict, (_, item), {**rows}:
            return all(conforms(row, item) for row in rows.values())
        case record, arguments, {**rows} if is_typeddict(record) and record.__required_keys__ <= rows.keys():
            fields = get_type_hints(record)
            forms = applied(record.__type_params__, arguments, fields.values())
            return all(conforms(rows[key], form) for key, form in zip(fields, forms) if key in rows)
        case builtins.object, _, _:
            return True
        case builtins.float, _, _:
            return type(value) in {float, int}
        case kind, _, _:
            return type(value) is kind
```

`conforms(json.loads(line), Progress)` checks a message against the type that the generator wrote for it. No pattern repeats its fields, no `cast` follows, and a new field or case needs no change here. Unknown keys pass, as they do in a mapping pattern. `applied` replaces type parameters by the arguments given. It knows the forms our generator writes, over values from JSON. Rules a type cannot say (a counter without gaps) stay with the record that uses the value.

- Read `fields(record)` to decode, print or compare a dataclass, and `get_args(State.__value__)` for the literals of `type State = Literal[...]`
- Give enum members their facts as a row (`DRAIN = "drain", timedelta(seconds=8)`). `__new__` assigns `_value_` and each fact the class annotates
- Keep one table per key, with every fact of the key in its row (parser beside the text that says what it accepts)
- Use a lookup as a parser (`{"true": True, "false": False}.get`)
- Leave out absent fields where the message is written, in one place for all messages
- Convert values JSON cannot hold in one `default` of `json.dumps`
- Pass `t"..."` to a renderer that escapes values. It receives them apart from the text around them

## [08]-[SMELLS]

Follow each form to the decision behind it and rebuild there. Rewriting the expression in place keeps the decision where it was.

| [INDEX] | [SMELL]                                                       | [REBUILD]                                                       |
| :-----: | :------------------------------------------------------------ | :-------------------------------------------------------------- |
|  [01]   | Parameter set to `None` in a loop to switch its work off      | `takewhile` for the part before, or a case of the loop's state  |
|  [02]   | `kind` field that the record's own methods match              | One record per kind, or a field with the function that differs  |
|  [03]   | `isinstance(outcome, str)` over a union of records and words  | One `match` over all its cases                                  |
|  [04]   | Patterns that spell out a generated `TypedDict`               | `conforms` over that type                                       |
|  [05]   | `cast` over an optional stream or decoded JSON                | Class pattern or `TypeIs` that proves it                        |
|  [06]   | Nested functions that append to lists around them             | Parts returned as values and joined by the caller               |
|  [07]   | `match` arm that contains an algorithm                        | Method of the case, or a function over its fields               |
|  [08]   | Conditional expression inside a conditional expression        | `match`, or a table when only values differ                     |
|  [09]   | `getattr(form, "__origin__", form)`                           | `get_origin(form) or form`                                      |
|  [10]   | `lambda _, key=key: rows.pop(key)`                            | `finally` in the coroutine of the task                          |
|  [11]   | `serving.add_done_callback(lambda _: waiting.cancel())`       | `asyncio.wait` over both, until the first completes             |
|  [12]   | `import_module("...")` behind a `sys.modules` test, repeated  | One function per integration, with a stand-in that does nothing |
|  [13]   | `options.get("slots", 1)` where the option is used            | Defaults on keyword parameters, or one record that has them     |
|  [14]   | `isinstance(error, TimeoutExpired)` in `except BaseException` | `except TimeoutExpired` for the answer, `with` for the cleanup  |
|  [15]   | `while True` around a one-second timeout                      | Wait for the event, then one bounded read                       |
|  [16]   | Module-level dictionary that functions add to and remove from | Owner with a scope                                              |
|  [17]   | Property that builds a collection at each read                | Field, or a local of its one reader                             |
|  [18]   | Test parameter that selects rows of tables in the body        | Inputs and expected values themselves in `pytest.param`         |
|  [19]   | Program text in an f-string with doubled braces               | Constant program that reads its data as JSON from its input     |
