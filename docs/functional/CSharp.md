# [FUNCTIONAL_CSHARP]

Compute a decision from values, let the compiler check its cases and perform the work it asks for last. [Functional design](../quality/Functional.md) holds the rules every language shares. [C# and .NET](../dotnet/DotNet.md) explains what the compiler and the runtime do with these forms, and [architecture](../architecture/CSharp.md) says where a declaration belongs.

Where C# runs here decides which forms it can take. No project sets `LangVersion`, so each takes the default of its framework, also under a newer SDK.

| [INDEX] | [SOURCE]                                                 | [FRAMEWORK] | [LANGUAGE] |
| :-----: | :------------------------------------------------------- | :---------- | :--------- |
|  [01]   | `Zirbana.Engine` and its generated operations            | .NET 11     | C# 15      |
|  [02]   | Programs in tests                                        | .NET 12     | C# 15      |
|  [03]   | `Zirbana` and its generated connections                  | .NET 10     | C# 14      |
|  [04]   | `Zirbana.Definition` and its generated builders          | .NET 10     | C# 14      |
|  [05]   | `Reading.cs`, compiled in `Zirbana` and copied into apps | .NET 10     | C# 14      |

Apps compile the copy of `Reading.cs` under their own settings. It takes nothing newer than C# 14, names every namespace it uses and assumes no implicit `using`.

- `closed record`, `union`, `with(…)` in a collection expression, a labeled `break` and joins that return tuples are for C# 15 alone
- Elsewhere an `abstract record` with a private constructor and nested cases takes the place of `closed record` and `union`
- Every row has `extension` blocks, `field`, `owner?.Member = value` and `(text, out value) =>` without types

## [01]-[SHAPES]

Choose a type by what its readers decide with it. When every value the type can hold has a meaning, the constructor is the only place that checks.

```csharp
using System.Globalization;

public sealed record Port
{
    private Port(ushort number) => Number = number;

    public ushort Number { get; }

    public static Port? Parse(string text) =>
        ushort.TryParse(text, NumberStyles.None, CultureInfo.InvariantCulture, out ushort number) && number > 0 ? new(number) : null;
}

public closed record Endpoint
{
    public required string Host { get; init; }

    public sealed record Unpublished : Endpoint;

    public sealed record Published(Port Port) : Endpoint;

    public sealed record Secured(Port Port, string Certificate) : Endpoint;

    public Uri? Address => this switch
    {
        Unpublished => null,
        Published { Port: var port } => new UriBuilder("http", Host, port.Number).Uri,
        Secured { Port: var port } => new UriBuilder("https", Host, port.Number).Uri,
    };
}
```

Whoever receives a `Port` checks nothing, and `with` cannot change it, as `Number` has no `init`. One record with `Port? Port`, `bool IsSecured` and `string? Certificate` would also hold a certificate without a port, and each reader would combine the members again. `Address` decides once, beside the cases it reads.

| [INDEX] | [VALUE]                                     | [FORM]                                                         |
| :-----: | :------------------------------------------ | :------------------------------------------------------------- |
|  [01]   | Alternative states, each with its own data  | `closed record` with nested `sealed record` cases              |
|  [02]   | Alternatives among types that exist already | `union`                                                        |
|  [03]   | Fixed words without data                    | `enum`                                                         |
|  [04]   | Fixed words that hold data or behavior      | `sealed class` with a private constructor and static instances |
|  [05]   | Text or number under a rule                 | `sealed record` with a private constructor and `Parse`         |
|  [06]   | Text or number whose zero value is valid    | `readonly record struct`                                       |

- Read `bool` and nullable members that later conditions combine as the cases of a missing `closed record`
- Put values that are present together behind one `?`, in a record or in a case
- Wrap an answer that can itself be `null` in a record. `T?` cannot tell it from no answer, and a `bool` beside it leads to `value!`
- Give a value a type of its own once a step makes it usable (opened, delivered). No member then throws because the step is missing
- Take what every caller states as a positional parameter or a `required` member. Give the rest as `init` members whose default does nothing
- Leave `union` to alternatives. Over a single type it adds an empty state and nothing else

## [02]-[FUNCTIONS]

Decide for each parameter whether the function needs an answer its caller has, or a call it can make. A started `Task` has already acted. Work that can be skipped, delayed or repeated therefore arrives as a function.

```csharp
using System.Text.Json;
using System.Text.Json.Serialization.Metadata;

internal sealed class Recording(Func<string, Task<JsonElement?>> find, Func<string, JsonElement, Task> save)
{
    public async Task<TResult?> StepAsync<TResult>(string name, JsonTypeInfo<TResult> contract, Func<Task<TResult>> effect)
    {
        JsonElement result = await find(name).ConfigureAwait(false) ?? await RunAsync().ConfigureAwait(false);
        return result.Deserialize(contract);

        async Task<JsonElement> RunAsync()
        {
            JsonElement produced = JsonSerializer.SerializeToElement(await effect().ConfigureAwait(false), contract);
            await save(name, produced).ConfigureAwait(false);
            return produced;
        }
    }
}
```

`effect` runs only when `find` has no record, as `??` evaluates its right side on `null`. The class takes the functions it calls, so a test replaces them with a dictionary. First runs and replays both return what was read back from JSON, so a member the contract drops is missing on the first run already. `contract` comes from the caller, whose generated context knows `TResult` under Native AOT.

- Replace a `bool` that selects a path with what the path needs: a value, a function or a case. A step that some callers add belongs to them
- Split a function whose optional parameters exclude each other. Each operation then calls the step they share
- Let every overload adapt its arguments and call one body. Move a choice into an argument's type before choices multiply overloads
- Keep an overload per delegate type where callers write lambdas, as a lambda converts to no case of a `union`
- Give neighbors of one type a type each, or name them at the call. Swapped `string` IDs compile
- Mark lambdas `static` and pass their state to the overload that takes it
- Add operations to an `enum`, an interface or a type of another library in one `extension` block per receiver
- Take `params ReadOnlySpan<T>` for items read during the call, and `params IEnumerable<T>` when callers pass queries
- Take the text of an argument with `[CallerArgumentExpression]`, never from the caller
- Keep a step that one method uses as a local function, `static` when it captures nothing

## [03]-[BRANCHING]

Decide where the inputs first meet and return the answer. A `switch` expression over a tuple is a decision table. Each arm is one rule, the first match wins, and the compiler reports a combination that no arm covers.

```csharp
public closed record Outcome
{
    public sealed record Completed : Outcome;

    public sealed record Retry(string Reason, TimeSpan? Delay = null) : Outcome;

    public sealed record Failed(string Reason) : Outcome;

    public Outcome Resolve(bool isCommitted, int attemptsLeft) => (this, isCommitted, attemptsLeft) switch
    {
        (_, true, _) => new Completed(),
        (Retry { Reason: var reason }, false, <= 0) => new Failed(reason),
        (Completed or Retry or Failed, false, _) => this,
    };
}
```

Commits complete the job, whatever its handler returned afterwards. Retries without attempts left are failures. The last arm names every case, so a fourth case draws a warning here until somebody decides it. `(_, false, _)` would answer for that case unseen.

- End a `switch` over an `enum` or an `abstract record` with `_ => throw new UnreachableException()`, and refuse unknown words at the boundary
- Bind the value a test proves (`is { } receipt`). `HasValue`, `.Value` and `!` repeat the test or skip it
- Write the condition as a pattern on the subject (`{ Length: > 0 }`, `> 0 and <= 65535`) before you reach for `when`
- Compute what every arm reads before the `switch`, and apply what every arm does after it
- Use a `switch` statement to dispatch, one effect per arm. When its arms assign or return a value, it is an expression
- Check arguments with the `ThrowIf` methods at the public entry. Behind it the type is the proof

## [04]-[ITERATION]

Choose a traversal by what its caller gets back. Loops remain where each round waits for input or acts on it. Give such a loop a state record and a pure step, so that the loop only reads and reports.

```csharp
public sealed record Entry(Guid Run, ulong Sequence);

public closed record Position
{
    public sealed record Unknown : Position;

    public sealed record Following(Guid Run, ulong Sequence) : Position;

    public sealed record Lost(Following? Last) : Position;

    public Position Read(Entry? entry) => (this, entry) switch
    {
        (Unknown, { } first) => new Following(first.Run, first.Sequence),
        (Unknown, null) => new Lost(null),
        (Following last, { } next) when next == new Entry(last.Run, last.Sequence + 1) => last with { Sequence = next.Sequence },
        (Following last, _) => new Lost(last),
        (Lost, _) => this,
    };
}
```

Lines that cannot be decoded arrive as `null`. The loop reads a line, assigns `position = position.Read(entry)` and reports while `position` is `Following`. Without the record, the loop would set its listener to `null` after a gap, remember the last sequence in a second local and `continue` from each failure. `entries.Aggregate((Position)new Position.Unknown(), static (position, entry) => position.Read(entry))` replays a session without a process.

- Leave a query lazy for one reader. Store it (`[.. rows]`) for a second one, or before its cursor, transaction or lock ends
- Keep `Select` pure and perform effects in a `foreach`, where a reader expects them

## [05]-[FAILURE]

Choose the form by what the caller does next. What it handles is a case of the result. What stops it is an exception with the data its recovery needs.

```csharp
using System.Data.Common;

internal closed record Commit
{
    internal sealed record Confirmed : Commit;

    internal sealed record Refused(DbException Cause) : Commit;

    internal sealed record Unknown(Exception Cause) : Commit;

    public static async Task<Commit> SendAsync(DbTransaction transaction, CancellationToken cancellationToken)
    {
        try
        {
            await transaction.CommitAsync(cancellationToken).ConfigureAwait(false);
            return new Confirmed();
        }
        catch (DbException cause) when (cause.SqlState is "40001" or ['2', '3', ..])
        {
            return new Refused(cause);
        }
        catch (Exception cause)
        {
            return new Unknown(cause);
        }
    }
}
```

Each `catch` knows what failed, as the `try` holds one call. With the app's writes in the same block, a flag set just before the commit would have to tell their failures from its own. PostgreSQL rolls back when it reports a serialization failure (`40001`) or a violated constraint (class `23`), so the caller can send a new transaction after `Refused`. After `Unknown` it has to read the record back first.

- Turn the `bool` with `out`, `-1` or `null` of a library into `T?` or a case at the call
- Return a failure that the same method would catch. An exception thrown to leave a step hides a branch
- Filter with `when`, which leaves every other failure alone. A plain `catch (Exception)` is for a boundary that reports or returns the cause
- End a cancelled call with an `OperationCanceledException` that holds the caller's token
- Expose an exception's data as properties and derive the message from them once. Callers match `{ Receipt: { } receipt }`, never text
- Write one complete message per case, without fragments that a condition splices in
- Decide where the failure of an app's callback goes before you call it. Ending the session with it tells the app, an empty `catch` hides it
- Collect independent faults inside the object that reads, with the placeholders it needs. Release a result only when it holds no fault
- Raise a stored exception with `ExceptionDispatchInfo.Throw`, which keeps its stack trace

## [06]-[EFFECTS]

Decide who performs the work, how often and until when. Keep state that concurrent calls change as one immutable value. A pure transition returns the next stage together with the answer its caller acts on.

```csharp
using System.Diagnostics;

internal enum CancellationReason { LeaseLost, Shutdown, Timeout }

internal closed record Stage
{
    internal sealed record Open(int Calls, CancellationReason? Reason = null) : Stage;

    internal sealed record Ended : Stage;

    public (Stage Next, string? Refusal) Begin() => this switch
    {
        Open { Reason: { } reason } => (this, $"The attempt was cancelled: {reason}"),
        Open open => (open with { Calls = open.Calls + 1 }, null),
        Ended => (this, "The attempt has ended"),
    };

    public (Stage Next, bool IsFirst) Cancel(CancellationReason reason) => this switch
    {
        Open { Reason: null } open => (new Open(open.Calls + 1, reason), true),
        Open or Ended => (this, false),
    };

    public (Stage Next, bool IsLast) End() => this switch
    {
        Open { Calls: > 1 } open => (open with { Calls = open.Calls - 1 }, false),
        Open => (new Ended(), true),
        Ended => throw new UnreachableException(),
    };
}

internal sealed class Attempt : IAsyncDisposable
{
    private readonly Lock _gate = new();
    private readonly CancellationTokenSource _cancellation = new();
    private readonly TaskCompletionSource _drained = new(TaskCreationOptions.RunContinuationsAsynchronously);
    private Stage _stage = new Stage.Open(1);
    private bool _isDisposed;

    public Task CallAsync(Func<CancellationToken, Task> call) =>
        Advance(static stage => stage.Begin()) is { } refusal
            ? throw new InvalidOperationException(refusal)
            : TrackAsync(() => call(_cancellation.Token));

    public Task CancelAsync(CancellationReason reason) =>
        Advance(stage => stage.Cancel(reason)) ? TrackAsync(_cancellation.CancelAsync) : Task.CompletedTask;

    public async ValueTask DisposeAsync()
    {
        if (!Interlocked.Exchange(ref _isDisposed, true)) Release();
        await _drained.Task.ConfigureAwait(false);
        _cancellation.Dispose();
    }

    private async Task TrackAsync(Func<Task> work)
    {
        try
        {
            await work().ConfigureAwait(false);
        }
        finally
        {
            Release();
        }
    }

    private void Release()
    {
        if (Advance(static stage => stage.End())) _drained.SetResult();
    }

    private TAnswer Advance<TAnswer>(Func<Stage, (Stage, TAnswer)> transition)
    {
        lock (_gate)
        {
            (_stage, TAnswer answer) = transition(_stage);
            return answer;
        }
    }
}
```

`Advance` runs a transition once, under the lock, and its caller refuses, cancels or finishes after the lock. The answer cannot be read off the stage: every `End` changes it, and one of them finishes the wait. A counter, a flag and a nullable reason would have to agree by hand in every method that takes the lock.

Owners count as the first call and leave in `DisposeAsync`. Cancelling counts as a call too, so the source is disposed [after its last callback](../dotnet/DotNet.md#062-cancellation) and nobody cancels it later.

| [INDEX] | [STATE_CHANGED_BY]                 | [FORM]                                                           |
| :-----: | :--------------------------------- | :--------------------------------------------------------------- |
|  [01]   | One loop                           | Local of that loop, without a lock                               |
|  [02]   | Any call, and the first one acts   | `ImmutableInterlocked.Update`, which tells whether it changed    |
|  [03]   | Any call, and each needs an answer | Transition under a `Lock` that returns the answer                |
|  [04]   | Each call, under its own key       | `ConcurrentDictionary`, whose entry the same call removes        |
|  [05]   | One call that takes a resource     | `Interlocked.Exchange(ref _owned, null)`, `null` for later calls |

- Compute in a transition and start nothing. `Update` runs it again after a lost race
- Keep one owner for an opened resource. Open it under `await using`, or dispose it in a `catch` when handing it over fails
- Give a process, its pipes and their readers one owner in place of nested `try` blocks. A method returns its exit status, as `DisposeAsync` cannot
- Give each pipe a task that returns what it learned, its failure included. Decide once, after all have ended
- Pass the caller's token to every call that can stop, and `CancellationToken.None` to cleanup that has to finish

## [07]-[MESSAGES]

Declare each message of a protocol as a type and let a source-generated context write it. Names, units and omissions then stand once.

```csharp
using System.Globalization;
using System.Text.Json;
using System.Text.Json.Serialization;

[JsonUnion(TypeClassifier = typeof(JsonUnionTypeStructuralClassifier))]
internal union Message(Signal, Opening, Recording);

[JsonConverter(typeof(JsonStringEnumConverter<Signal>))]
internal enum Signal
{
    [JsonStringEnumMemberName("shutdown")]
    Shutdown,
}

internal sealed record Opening(Worker Open);

internal sealed record Worker(string Queue, int Slots, TimeSpan? Timeout = null);

internal sealed record Recording(Step Record);

internal sealed record Step(string Name, JsonElement Result, string? Receipt = null);

internal sealed class MicrosecondsConverter : JsonConverter<TimeSpan>
{
    public override TimeSpan Read(ref Utf8JsonReader reader, Type typeToConvert, JsonSerializerOptions options) =>
        reader.GetString() is [.. var digits, 'u', 's'] && long.TryParse(digits, NumberStyles.AllowLeadingSign, CultureInfo.InvariantCulture, out long count)
            ? TimeSpan.FromMicroseconds(count)
            : throw new JsonException();

    public override void Write(Utf8JsonWriter writer, TimeSpan value, JsonSerializerOptions options) =>
        writer.WriteStringValue(string.Create(CultureInfo.InvariantCulture, $"{value.Ticks / TimeSpan.TicksPerMicrosecond}us"));
}

[JsonSourceGenerationOptions(
    PropertyNamingPolicy = JsonKnownNamingPolicy.SnakeCaseLower,
    DefaultIgnoreCondition = JsonIgnoreCondition.WhenWritingNull,
    RespectRequiredConstructorParameters = true,
    Converters = [typeof(MicrosecondsConverter)])]
[JsonSerializable(typeof(Message))]
internal sealed partial class ProtocolJson : JsonSerializerContext;
```

This writes and reads `"shutdown"`, `{"open":{"queue":"uploads","slots":4}}` and `{"record":{"name":"charge","result":[7]}}`. An `enum` holds the words. Each object under a key is a record whose one member is that key, and the classifier selects the case by it. One record with a nullable member per message could also hold none, or all at once.

`Result` is a value of the app. The [app's own options](../dotnet/DotNet.md#041-source_generation) turn it into a `JsonElement` before it enters a message, so neither side's names and converters reach the other.

- Channels and pipes take `Message`. A `JsonObject` filled key by key repeats names and conditions, and a misspelled key compiles
- State the spelling of a word at its `enum` member. Text made from the C# name changes the protocol with a rename

## [08]-[SMELLS]

Each form below follows from a decision made too late or in more than one place. Rebuild the decision, and the form goes with it.

| [INDEX] | [SMELL]                                                        | [REBUILD]                               |
| :-----: | :------------------------------------------------------------- | :-------------------------------------- |
|  [01]   | Tuple passed from method to method                             | Record, with those methods as members   |
|  [02]   | JSON text assembled by interpolation or kept in a field        | Typed value, written at the boundary    |
|  [03]   | `store is "postgres"` in more than one member                  | Kind decoded once, or a type per store  |
|  [04]   | `if`/`else if` over one argument, each branch a program        | `switch` that calls a function per word |
|  [05]   | Locals declared empty ahead of the `try` that assigns them     | Method that returns them                |
|  [06]   | `(command.A, command.B) = (true, true)` over unrelated members | Object initializer                      |
