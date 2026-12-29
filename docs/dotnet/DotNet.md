# [CSHARP_AND_DOTNET]

C# apps read settings through generated readers and use the SDK to send typed requests and exchange messages with the engine. See [architecture](../architecture/CSharp.md) for ownership, [functional C#](../functional/CSharp.md) for decisions and effects, and [MSBuild](MSBuild.md) for project and package behavior.

## [01]-[VERSIONS]

Each project uses the compiler from the .NET SDK and the [default C# version](https://learn.microsoft.com/en-us/dotnet/csharp/language-reference/language-versioning) for its target framework. The framework determines which library members a project can call. The application selects the runtime that executes those calls.

| [INDEX] | [PROJECT]                  | [TARGET]  | [LANGUAGE] | [EXAMPLES]                                     |
| :-----: | :------------------------- | :-------- | :--------- | :--------------------------------------------- |
|  [01]   | [`Zirbana`][app]           | `net10.0` | C# 14      | Extension blocks on sender and queue types     |
|  [02]   | [`Zirbana.Engine`][engine] | `net11.0` | C# 15      | Closed records, unions and process exit status |

[app]: ../../sdks/dotnet/Zirbana/Zirbana.csproj
[engine]: ../../sdks/dotnet/Zirbana.Engine/Zirbana.Engine.csproj

Generated readers compile under the app's own settings. Choose syntax that every app sharing the reader source can compile. Upgrading the compiler in the engine project leaves the app's language version unchanged.

## [02]-[TYPES_AND_BINDING]

### [02.1]-[RECORDS]

[Records](https://learn.microsoft.com/en-us/dotnet/csharp/language-reference/builtin-types/record) synthesize equality over their fields. Array fields compare by identity, so records holding distinct arrays can compare unequal even when the elements match in order.

- `init` limits property assignment to construction. A caller that retains the referenced collection can still change its contents
- `with` copies references. Copy mutable inputs at the point where the result must become an independent snapshot
- Compute properties from current fields. A stored calculation copied by `with` can still describe the previous values
- `required` obliges C# callers to initialize a member. Its type determines whether the value can be null
- Default struct values and fresh array elements have zeroed fields even when the struct declares a parameterless constructor

For example, `default(InitialPosition)` means the start of a stream. The reader gives the default its meaning without relying on a constructor call.

### [02.2]-[ALTERNATIVES]

[Closed classes](https://learn.microsoft.com/en-us/dotnet/csharp/language-reference/keywords/closed) let the compiler find the direct descendants of a base in its assembly. A `closed record` is abstract. Seal each concrete case to prevent further derivation. A generic case must use every type parameter in its base type specification.

Match each case in a `switch` expression to cover the hierarchy. A guarded arm leaves the case open when the guard fails. Adding a case can produce a warning when callers recompile. An older caller can throw `SwitchExpressionException` when it encounters the new case.

[Unions](https://learn.microsoft.com/en-us/dotnet/csharp/language-reference/builtin-types/union) combine existing types. In the [generated operations][operations], `Attempts` accepts a string or an unsigned count. The compiler creates a struct whose `Value` stores the selected case as `object?`. A numeric case boxes on entry.

[Daemon policies](../../crates/hosts/service-manager/supervision.rs) allow a positive count or `unlimited`. For a policy from the engine, `policy.Attempts is uint limit && starts >= limit` binds the count and compares it with the observed number of starts. The union alone cannot rule out zero or arbitrary text in a caller's input.

Use the `null` pattern to match the empty contents of a default union. Even when every declared case excludes null, an array of unions starts with empty elements. Use `attempts is not null` to test for a value. The pattern `attempts is { }` tests the union struct itself and always matches here.

### [02.3]-[CALLS]

[C# 14](https://learn.microsoft.com/en-us/dotnet/csharp/whats-new/csharp-14) introduces extension blocks and broader span conversions. Recompiling a caller can change which member binds when the receiver gains an instance member or a new overload accepts a span.

- C# considers extension methods only when it finds no applicable instance method
- Generic constraints restrict the inferred type arguments. Supply the argument at the call when no input determines it
- Put serializer attributes on a positional record's property with `[property: JsonPropertyName("name")]`
- Give collection expressions a target type. Spreads enumerate their sources when the collection is built
- In [C# 15](https://learn.microsoft.com/en-us/dotnet/csharp/whats-new/csharp-15), `[with(comparer), .. values]` passes a comparer at construction

## [03]-[JSON]

### [03.1]-[PRESENCE]

Omitting a property can select an engine default, while passing JSON null can request different behavior. [`LogsInput.Tail`][operations] represents both with [`Optional<ulong?>`](../../sdks/dotnet/Zirbana.Engine/Operations.cs).

| [INDEX] | [INITIALIZER]                       | [JSON]         | [REQUEST]                      |
| :-----: | :---------------------------------- | :------------- | :----------------------------- |
|  [01]   | Omit `Tail`                         | Member absent  | Use the engine's default limit |
|  [02]   | `Tail = new Optional<ulong?>(null)` | `"tail": null` | Read every line                |
|  [03]   | `Tail = new Optional<ulong?>(0)`    | `"tail": 0`    | Request zero lines             |

`WhenWritingDefault` omits the unset struct. Passing a value to the constructor sets `IsSet` even for null. The converter then writes the contained value. The [Rust request](../../crates/infrastructure/deployment/requests/access.rs) owns the limit used on omission.

[Required JSON properties](https://learn.microsoft.com/en-us/dotnet/standard/serialization/system-text-json/required-properties) must appear in the document. `RespectRequiredConstructorParameters` also requires parameters without defaults. [`RespectNullableAnnotations`](https://learn.microsoft.com/en-us/dotnet/standard/serialization/system-text-json/nullable-annotations) concerns explicit nulls. It cannot enforce the nullability of a root value, a collection element or a generic member.

### [03.2]-[CASE_SELECTION]

[Polymorphic records](https://learn.microsoft.com/en-us/dotnet/standard/serialization/system-text-json/polymorphism) use a discriminator. `OperationResult<T>` uses `status` and `ApplyReport` uses `kind`. In .NET 11, one [open generic registration](https://learn.microsoft.com/en-us/dotnet/standard/serialization/system-text-json/polymorphism#configure-open-generic-derived-types) for `OperationResultCompleted<>` maps the tag `completed` to the case for each report type. `OperationJson` permits metadata after other fields, which can require buffering before the serializer knows the case.

For [unions in .NET 11](https://learn.microsoft.com/en-us/dotnet/core/whats-new/dotnet-11/libraries), System.Text.Json writes the active value directly. The JSON token kind distinguishes strings from numbers. When alternatives are all objects, the [generator](../../crates/definition/bindings/operations/dotnet.rs) can emit a classifier that considers required properties and literal values. Give each alternative a distinguishing field. A broad match can otherwise select a case before a more specific one.

### [03.3]-[SERIALIZER_CONTEXTS]

[Source generation](https://learn.microsoft.com/en-us/dotnet/standard/serialization/system-text-json/source-generation) makes type metadata available without runtime reflection. Each context needs the types it reads or writes, including concrete generic arguments reached through custom converters.

- `OperationJson` defines metadata for each operation's input, result and progress messages
- [`WorkerJson`][worker] reads worker events and writes protocol messages. The app supplies the types of its own payloads, signals and step results
- For a trimmed or Native AOT app, pass the options of the app's `JsonSerializerContext` to the sender and to `WorkerOptions.Json`

When a [`JsonElement`](https://learn.microsoft.com/en-us/dotnet/standard/serialization/system-text-json/use-dom) borrows storage from a `JsonDocument`, read it while the document is open or call `Clone` before returning it. `JsonValueKind.Undefined` describes an uninitialized element. `JsonValueKind.Null` describes a JSON value. A recorded step can return null, so a missing result and a recorded null must remain distinct.

## [04]-[TASKS_AND_CANCELLATION]

Awaiting a task that has already completed lets the caller continue on the same thread. [`ConfigureAwait(false)`](https://devblogs.microsoft.com/dotnet/configureawait-faq/) lets the continuation run without returning to the captured synchronization context. `ExecutionContext` still flows by default. [`JobAttempt`][job] uses `AsyncLocal<int?>` to retain the enclosing step across awaits.

- Await a [`ValueTask`][value] once. To share completion, call `AsTask` once and retain the task
- `TaskCompletionSource<T>` with `RunContinuationsAsynchronously` keeps waiting continuations from running inline inside the call that completes it
- Use `TrySetResult` when more than one caller can race to finish the same request
- [`Task.WhenAll`][all] waits for every supplied task. On success the result array follows input order, independent of completion order
- Inspect the combined task's `Exception` for all faults. Awaiting it can expose a single exception

[`WaitAsync(token)`][wait] can cancel a wait while the operation continues. Pass the token to the operation when the owner also wants to stop the work. A [registration][register] can run synchronously during `Register` if cancellation already occurred. Initialize its inputs first. Dispose the registration before disposing an object the callback uses.

[value]: https://learn.microsoft.com/en-us/dotnet/api/system.threading.tasks.valuetask
[all]: https://learn.microsoft.com/en-us/dotnet/api/system.threading.tasks.task.whenall
[wait]: https://learn.microsoft.com/en-us/dotnet/api/system.threading.tasks.task.waitasync
[register]: https://learn.microsoft.com/en-us/dotnet/api/system.threading.cancellationtoken.register

## [05]-[PROCESSES]

[`Engine.Command`](../../sdks/dotnet/Zirbana.Engine/Engine.cs) returns a `ProcessStartInfo`. Keep arguments separate so a path with spaces stays one argument. Working directory and environment overrides apply to the child. The caller starts and disposes the process. For a command that needs no input, `RunAsync` captures both output streams and returns a `ProcessTextOutput` with the exit status.

[`InvokeAsync`](../../sdks/dotnet/Zirbana.Engine/Operations.cs) owns a complete exchange.

1. Start reading standard output and standard error concurrently. A child blocked on a [full pipe][pipe] cannot finish its other stream
2. Serialize one request to standard input and close the writer to signal the end of the document
3. Decode progress from prefixed lines on standard error when requested. Keep other diagnostics apart from the result on standard output
4. Wait for process termination and decode the operation result, including any [reported failure](../functional/CSharp.md#02-decisions)

If the token is already canceled on entry, `InvokeAsync` throws `OperationCanceledException` without starting a process. Later cancellation signals the client process. A [deployment worker](../design/releases.md#03-interruption) can keep running. If the SDK can decode the final reply, it returns the result even when the caller has requested cancellation.

When the reply is missing or unreadable, `InvokeAsync` throws `OperationException` with `Operation`, `ExitStatus`, `Diagnostics` and any available `RunFollowInput` in `Follow`. If the caller requested cancellation, `InvokeAsync` wraps that exception in `OperationCanceledException`. Read the original exception from `InnerException`.

When the original exception matches `OperationException { Follow: { } follow }`, use `await engine.InvokeAsync(Requests.RunFollow, follow)` to observe the existing run without repeating the interrupted action. If you supply a cancellation token for this call, use one that is still active.

For `Requests.RunFollow`, `Requests.RunCancel` and `Requests.RunResume`, `InvokeAsync` takes the run identity and starting cursor from the input even with progress disabled. For other operations the SDK learns the run identity from progress.

### [05.1]-[PROGRESS]

`InvokeAsync` calls `IProgress<Progress>.Report` in input order. Once the SDK knows the run, an event for a different run or a gap in the sequence stops further updates. An unreadable progress record has the same effect. The SDK continues reading diagnostics and the final reply.

When `Report` throws `OperationCanceledException` and the caller's token is canceled, the SDK stops reporting progress, keeps the previous cursor and still reads the final reply. If the interrupted notification first identified the run, `Follow` retains its identity without a cursor. Other exceptions from `Report` interrupt the exchange.

[`Progress<T>`](https://learn.microsoft.com/en-us/dotnet/api/system.progress-1) posts callbacks through the synchronization context it captures at construction. A callback can still be pending when `Report` returns. For [replay](../design/releases.md#031-results), set `After` to the last sequence processed without a gap, even when `Follow` reports a later one.

### [05.2]-[TERMINATION]

[Process APIs in .NET 11](https://learn.microsoft.com/en-us/dotnet/core/whats-new/dotnet-11/libraries#process-api-expansion) distinguish signaling from waiting. `Signal(PosixSignal.SIGTERM)` requests termination on Unix. `WaitForExitStatusAsync` returns a `ProcessExitStatus` that distinguishes an exit code from a terminating signal. Keep both possibilities when reporting a command. The result of the typed operation and the exit status of a program that it ran are separate facts.

[pipe]: https://learn.microsoft.com/en-us/dotnet/api/system.diagnostics.process.standardoutput

## [06]-[WORKER_STREAMS]

Workers keep a process open across deliveries. [`Worker.cs`][worker] routes concurrent requests through a channel to one writer. [`SerializeAsyncEnumerable`][serialize] with `topLevelValues: true` terminates each JSON value with a line feed so the receiver can read requests before the sequence ends.

### [06.1]-[READING]

Reads from a [`PipeReader`](https://learn.microsoft.com/en-us/dotnet/standard/io/pipelines) can split a line across buffers or return a batch of lines at once. A UTF-8 character can cross a segment boundary. Find the newline in the entire `ReadOnlySequence<byte>` and decode the complete slice.

- Drain the complete lines even when `ReadResult.IsCompleted` is true. No more bytes will arrive to finish a partial line
- In `AdvanceTo(consumed, examined)`, set `consumed` to the start of the bytes still needed and `examined` to the end of the search
- Mark the whole buffer examined only after searching it all. An unread complete line can otherwise wait for another write
- Copy any data that must survive `AdvanceTo`. The reader can reuse the buffer immediately

### [06.2]-[DELIVERY]

[Channels](https://learn.microsoft.com/en-us/dotnet/core/extensions/channels) separate concurrent producers from the writer that owns the stream. Set `SingleWriter` only if a single producer can write at a time. One task draining the channel says nothing about the number of producers.

Keep reading while handlers run. A handler can await a reply that only the reader can deliver. The worker locates the attempt by delivery ID and the attempt matches its pending request by number.

[`JobAttempt`][job] acknowledges the final result of an `ask` with `decoded` only after the decoder succeeds. If decoding that result fails, it sends `failed` with the reason even when cancellation has already arrived. Both messages identify the delivery and the original request.

Close the channel after producers finish, await its writer and release the process.

[operations]: ../../sdks/dotnet/Zirbana.Engine/Operations.g.cs
[worker]: ../../sdks/dotnet/Zirbana.Engine/Worker.cs
[job]: ../../sdks/dotnet/Zirbana.Engine/Job.cs
[serialize]: https://learn.microsoft.com/en-us/dotnet/api/system.text.json.jsonserializer.serializeasyncenumerable?view=net-11.0
