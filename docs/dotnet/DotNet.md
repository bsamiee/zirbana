# [CSHARP_AND_DOTNET]

What the compiler, the libraries and the runtime do beneath the C# of this repository, for whoever changes that code. [Functional C#](../functional/CSharp.md) says which form to take and lists where each language version applies. [Architecture](../architecture/CSharp.md) places declarations and generated files, and [MSBuild](MSBuild.md) covers project files and packages.

## [01]-[VERSIONS]

Compiler, framework and runtime change independently, and each decides something else.

| [INDEX] | [CHOICE]               | [DECIDES]                                                       | [CHOSEN_BY]              |
| :-----: | :--------------------- | :-------------------------------------------------------------- | :----------------------- |
|  [01]   | .NET SDK on the path   | Compiler, analyzers and build logic                             | Machine or `global.json` |
|  [02]   | `TargetFramework`      | Library members, their source generators, default `LangVersion` | Project file             |
|  [03]   | Runtime of the process | JIT, garbage collector and behavior of library members          | App                      |

- Source generators such as the one for JSON come with the framework. An app on .NET 10 keeps their .NET 10 limits under a newer SDK
- Compiled code keeps the overloads, conversions and `switch` cases of its build. Rebuild callers after a library gains one
- Instance members win over extension members, so an extension is no longer called once its receiver gains a member of that name

## [02]-[COMPILER]

### [02.1]-[NULLABILITY]

[Nullable annotations](https://learn.microsoft.com/en-us/dotnet/csharp/nullable-references) exist for the compiler alone. Deserializers, callers without the annotations and `default` can all put `null` into a `string`.

- `default` of a struct and the elements of a new array skip every constructor and hold `null` in non-nullable members, without a warning
- Without a constraint, `T?` means "may be `default`". For `int` it stays `int`, so a missing result looks like zero. Constrain `T` or return a case

### [02.2]-[DECLARATIONS]

[Records](https://learn.microsoft.com/en-us/dotnet/csharp/language-reference/builtin-types/record) get their equality, copies and text from the compiler.

- Equality compares each field with its default comparer. Arrays, lists and dictionaries compare by identity
- `with` copies every field first, the backing field of a lazy property (`field ??= …`) included, then runs the `init` accessors
- `ToString` prints every public property, computed ones too. One of the record's own type prints itself without end, so make it a method
- Attributes on a positional parameter stay on the parameter. `[property: JsonPropertyName("name")]` reaches the property
- Parameters of a primary constructor that members read become fields without `readonly`. Read the property where one is set from the parameter
- `[CallerFilePath]` holds the path the compiler saw, after `PathMap`

## [03]-[CLOSED_TYPES]

[Closed classes](https://learn.microsoft.com/en-us/dotnet/csharp/language-reference/keywords/closed) and [unions](https://learn.microsoft.com/en-us/dotnet/csharp/language-reference/builtin-types/union) reach other assemblies as metadata, which decides what a consumer can do with them.

Closed classes:
- Older compilers and other languages see an abstract class they cannot derive from. Their `switch` needs a default arm
- Seal the direct cases, as an open one lets every assembly derive below it
- Cases less accessible than the base leave every `switch` in other assemblies incomplete. Private cases keep an outcome opaque to the app
- New cases give callers a warning when they compile again. Callers built earlier throw `SwitchExpressionException`

Unions:
- `union` declares a struct with one `object? Value`. Value types box on entry
- `default` of a union and new array elements hold `null`, which no case matches. Only a `null` arm takes them
- Type, constant and relational patterns test the content. `{ }`, `var` and property patterns without a type test the struct and always see one
- Equality and `ToString` are those of any struct. Print `Value`

## [04]-[JSON]

### [04.1]-[SOURCE_GENERATION]

[Source generation](https://learn.microsoft.com/en-us/dotnet/standard/serialization/system-text-json/source-generation) writes the metadata of listed types at build time, so nothing reflects at run time. Our contexts cannot list the types of an app. Its values take the options it passes, which hold its own context.

```csharp
using System.Diagnostics.CodeAnalysis;
using System.Text.Json;

internal sealed class Payloads
{
    private readonly JsonSerializerOptions _options;

    [UnconditionalSuppressMessage("Trimming", "IL2026", Justification = "Without reflection, options that have no resolver are refused here")]
    [UnconditionalSuppressMessage("AOT", "IL3050", Justification = "Without reflection, options that have no resolver are refused here")]
    public Payloads(JsonSerializerOptions? options)
    {
        options?.MakeReadOnly(populateMissingResolver: true);
        _options = options ?? JsonSerializerOptions.Default;
    }

    public JsonElement Write<T>(T value) => value is JsonElement element ? element : JsonSerializer.SerializeToElement(value, _options.GetTypeInfo<T>());

    public T? Read<T>(JsonElement element) => element is T value ? value : element.Deserialize(_options.GetTypeInfo<T>());
}
```

`GetTypeInfo<T>()` needs no suppression, and throws for options without a resolver. `MakeReadOnly(populateMissingResolver: true)` gives them the one that reflects, and throws in an app without reflection. `JsonElement` passes through, as the context of an app does not list it. Any other type missing there throws and is named.

- `[JsonSerializable]` lists roots, and the types of their members follow. List what only a converter asks for, closed generics included
- On .NET 10, cast `options.GetTypeInfo(typeof(T))` to `JsonTypeInfo<T>`
- Options become read-only at first use and hold the metadata cache. Keep one instance and never build one per call
- Contexts that read or write asynchronously need `Metadata` mode. The fast path of `Serialization` mode writes synchronously alone
- Open generic converters and open generic derived types in attributes need .NET 11

Contexts of apps on .NET 10 have limits that .NET 11 lifted. They cannot use `private` members or constructors, and an omitted `init` member loses its initializer. Types an app serializes must work within both.

### [04.2]-[PRESENCE]

Omission, `null` and a value can be different requests. Declare which of them a member can express.

| [INDEX] | [MEMBER_WRITES]        | [DECLARATION]                                                                  |
| :-----: | :--------------------- | :----------------------------------------------------------------------------- |
|  [01]   | Nothing or a value     | `T?` under `WhenWritingNull`                                                   |
|  [02]   | `null` or a value      | `required T?` with `[JsonIgnore(Condition = JsonIgnoreCondition.Never)]`       |
|  [03]   | Nothing, `null`, value | Struct that records whether it was set, `WhenWritingDefault` and its converter |

[Reading](https://learn.microsoft.com/en-us/dotnet/standard/serialization/system-text-json/nullable-annotations) checks less than the types suggest:
- `required`, `[JsonRequired]` and `RespectRequiredConstructorParameters` refuse an absent member. Other absent members keep their default
- `RespectNullableAnnotations` refuses `null` for a member. It cannot check roots, collection elements or generic members
- `Deserialize` returns `null` for the document `null`, also for a non-nullable type argument
- Unknown members are skipped unless `UnmappedMemberHandling` is `Disallow`, and the last of equal names wins
- `JsonElement` members tell absence (`Undefined`) from a `null` in the document (`Null`). Writing an `Undefined` one throws

### [04.3]-[CASES]

JSON names no .NET type, so a [tag](https://learn.microsoft.com/en-us/dotnet/standard/serialization/system-text-json/polymorphism) or the [shape](https://learn.microsoft.com/en-us/dotnet/standard/serialization/system-text-json/union-types) of the value selects the case.

| [INDEX] | [CASE_CHOSEN_BY]     | [MEANS]                                          | [LIMITS]                                           |
| :-----: | :------------------- | :----------------------------------------------- | :------------------------------------------------- |
|  [01]   | Tag in the object    | `[JsonPolymorphic]` with `[JsonDerivedType]`     | Every case needs its line                          |
|  [02]   | Kind of token        | `union`, without attributes                      | One case per kind (SYSLIB1227)                     |
|  [03]   | Names of the members | `union` with `JsonUnionTypeStructuralClassifier` | Names at the root alone, no tagged or nested cases |
|  [04]   | Value of a member    | `union` with a `JsonTypeClassifierFactory`       | Code of its own, the narrowest case first          |

- State each tag. A tag inferred from a closed class (`InferClosedTypePolymorphism`) is the type's name, so a rename changes the protocol
- `AllowOutOfOrderMetadataProperties` accepts a tag behind other members and buffers the object until it finds one
- Unknown tags throw `JsonException`. A missing tag on an abstract base and a case without a line throw `NotSupportedException`
- Web defaults read numbers from strings too, so a `union` of a number and a `string` needs a classifier there
- JSON `null` reads as the default union when no case accepts `null`

### [04.4]-[VALUES]

- `JsonElement` borrows from its `JsonDocument`. Call `Clone` before the document closes, or read with `JsonElement.Parse`, which owns its data
- `JsonNode` has one parent. Assigning a node to a second object throws
- Documents nest up to 64 levels by default. Raise `MaxDepth` in the context that relays a payload of unknown depth

## [05]-[TRIMMING_AND_AOT]

`IsAotCompatible` marks a library trimmable and runs the [trimming, single-file and AOT analyzers](https://learn.microsoft.com/en-us/dotnet/core/deploying/native-aot/#aot-compatibility-analyzers) on each build. They analyze generated files too. Whether to publish as Native AOT is the app's choice (`PublishAot`).

- `IL2026` and `IL3050` report a call that needs types the trimmer cannot see or code generated at run time
- Take the overload with `JsonTypeInfo<T>` or the generic form of a member (`JsonStringEnumConverter<T>`, `Enum.GetValues<T>()`)
- Pass the warning on with `[RequiresUnreferencedCode]` and `[RequiresDynamicCode]` when the caller has to decide
- Suppress it with `[UnconditionalSuppressMessage]` in the one member that makes the call, when its justification holds for every caller
- `#pragma` and `[SuppressMessage]` silence our build alone. Publishing the app analyzes the assembly again and warns there

## [06]-[TASKS]

### [06.1]-[AWAITING]

Library code awaits with [`ConfigureAwait(false)`](https://devblogs.microsoft.com/dotnet/configureawait-faq/), so its continuation does not return to the caller's synchronization context.

- Awaiting a finished task goes on in the same call. Code behind an `await` can still run under the caller's lock or on its thread
- `await using` awaits the disposal in the captured context. `await using (resource.ConfigureAwait(false))` leaves it
- Exceptions from `DisposeAsync` replace the one already on its way
- `ConfigureAwaitOptions.SuppressThrowing` awaits a cleanup whose failure nobody acts on. It throws on a `Task<T>`, so convert that to `Task`
- `AsyncLocal<T>` flows into calls and tasks started below it, also with `ConfigureAwait(false)`. A value set in an async method ends with that method
- `TaskCompletionSource<T>` needs `RunContinuationsAsynchronously`, or its waiter runs inside the call and the lock that completes it
- Use `TrySetResult` where a reply, a cancellation and a lost connection can all finish the same request

### [06.2]-[CANCELLATION]

- `Cancel` runs the callbacks before it returns, under any lock its caller holds. `CancelAsync` sets the token and leaves them to the thread pool
- Keep the task of the first `CancelAsync`. A second call returns a finished one while the callbacks still run
- Dispose the source after that task. `Dispose` drops every callback that has not run, and whoever waits for one waits forever
- After `Dispose`, `Cancel` and `Token` throw and `CancelAsync` returns a failed task. Tokens taken before work on, except for their `WaitHandle`
- Sources without a timer, a linked token or a `WaitHandle` hold nothing to dispose. An app can read the `WaitHandle` of any token it gets
- `Register` runs its callback inside the call when the token is already cancelled. Initialize what the callback reads first
- Disposing a registration with `await using` waits for a callback that is running. Declare the registration after the object its callback uses
- `WaitAsync(token)` ends the wait. The operation goes on, and its failure needs another reader
- Linked sources throw with their own token, so test `IsCancellationRequested` of the token you gave
- Async iterators run nothing before the first `MoveNextAsync` and take the consumer's token through `[EnumeratorCancellation]`

## [07]-[PROCESSES]

Our .NET code runs the engine as a child process, and everything about it arrives through pipes and an [exit status](https://learn.microsoft.com/en-us/dotnet/core/whats-new/dotnet-11/libraries#process-api-expansion).

- Start reading both output streams before you write or wait. A child blocks on a full pipe
- Streams end when the last holder closes them. A process the child started can keep them open after the child has gone, so bound that read
- `ReadToEndAsync(token)` throws at the cancellation and loses what it had read. Copy `BaseStream` into a buffer of yours where cut output counts
- Close standard input after the last message. A child that reads to the end of its input waits for that
- Writes to a child that ended throw `IOException`. Go on to its output and exit status, which hold the reason
- `Process.RunAsync` and `Process.RunAndCaptureTextAsync` kill the child on cancellation. Send `SIGTERM` with `Signal` to one that has to finish work
- `Signal` returns `false` for a process that has ended, so a race with its end is no error
- `ProcessExitStatus.Signal` names the signal that ended the process. `ExitCode` is then 128 plus its number
- Disposing a `Process` leaves the child running. `KillOnParentExit` covers Linux and Windows, not macOS
- `File.OpenNullHandle()` as `StandardInputHandle` gives a child empty input

### [07.1]-[FRAMES]

Pipes keep the order of bytes and no boundaries. One read can return half a line or many lines, and a character can start in one segment and end in the next.

```csharp
using System.Buffers;
using System.IO.Pipelines;
using System.Runtime.CompilerServices;
using System.Text;

internal static class Lines
{
    public static async IAsyncEnumerable<string> ReadAsync(PipeReader pipe, [EnumeratorCancellation] CancellationToken cancellationToken = default)
    {
        for (ReadResult read = default; !read.IsCompleted;)
        {
            read = await pipe.ReadAsync(cancellationToken).ConfigureAwait(false);
            ReadOnlySequence<byte> rest = read.Buffer;
            while (rest.PositionOf((byte)'\n') is { } end)
            {
                yield return Encoding.UTF8.GetString(rest.Slice(0, end));
                rest = rest.Slice(rest.GetPosition(1, end));
            }

            bool isCut = read.IsCompleted && !rest.IsEmpty;
            pipe.AdvanceTo(rest.Start, rest.End);
            if (isCut) throw new EndOfStreamException();
        }
    }
}
```

`AdvanceTo` releases the bytes before its first position and marks those before its second as examined. The next read waits for bytes behind the examined ones. Streams that end within a line lost their last message, which this reader reports.

- Drain every complete line before you look at `IsCompleted`. The last read can hold lines
- Mark the whole buffer as examined only after searching it, or a complete line waits for bytes that may never come
- Copy what outlives `AdvanceTo`. The pipe reuses the memory
- Cancel the token to end this reader. `CancelPendingRead` wakes it alone, and it reads on
- Complete the pipe after leaving the loop early. Without `AdvanceTo`, it accepts no further read
- Decode a complete frame at once. Decoding segments one by one splits characters
- Write JSON lines with `SerializeAsyncEnumerable` and `topLevelValues: true`, which ends every value with a line feed

### [07.2]-[SESSIONS]

Workers and the engine exchange messages in both directions for as long as the process lives. One reader and one writer own the pipes, and a [channel](https://learn.microsoft.com/en-us/dotnet/core/extensions/channels) collects what handlers send.

- Let the only reader of the channel write to the stream. `SingleWriter` is a promise about producers that the channel does not check
- Keep reading while handlers run. A handler can wait for the reply that only the reader delivers
- Match replies to requests by an identifier in the message, never by order
- `Progress<T>` posts its callback, so `Report` returns before it ran. What it throws on the thread pool ends the process
- Other `IProgress<T>` types can run the callback at once, and then `Report` throws
- Store the `TaskCompletionSource<T>` of a request before you send it, as the reply can arrive first
- Fail every request that still waits once reading ends, for whatever reason it ended
- Complete the channel with an error (`TryComplete(error)`) to end the session from a handler. Whoever awaits its reader gets that error
- Shut down in order: end the handlers, complete the channel, await its reader, close the input, read the output to its end, wait for the exit

## [08]-[ADO_NET]

Both libraries take [`DbConnection`](https://learn.microsoft.com/en-us/dotnet/api/system.data.common.dbconnection) and `DbTransaction`, so an app brings any driver for PostgreSQL.

- Set `DbCommand.Transaction`. Some drivers refuse a command without it while a transaction is open
- `ExecuteScalarAsync` returns `null` without a row and `DBNull.Value` for a SQL `NULL`. Parameters need `DBNull.Value` for `NULL` as well
- Disposing a transaction without a commit should roll it back, as the driver implements it. Call `RollbackAsync` where the result matters
- `DbException.SqlState` holds the five characters of the server's code, or `null` when the failure came from the driver

## [09]-[ACTIVITIES]

Tracing needs no package. Libraries start [activities](https://learn.microsoft.com/en-us/dotnet/core/diagnostics/distributed-tracing-instrumentation-walkthroughs) from a static `ActivitySource`, and apps subscribe to its name.

- `StartActivity` returns `null` while nobody listens. Use `?.`, also for assignments
- `using Activity?` stops the activity at the end of its block. Set its status and tags before
- `Activity.Current` is an `AsyncLocal<T>`. Work started below an activity becomes its child
- `DistributedContextPropagator.Current` writes W3C headers since .NET 10, and nothing without a current activity
- `ActivityContext.TryParse` leaves `default` for a missing or malformed header. `StartActivity` then takes the current activity as parent, or none
