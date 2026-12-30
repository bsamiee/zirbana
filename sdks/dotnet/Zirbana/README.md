# [ZIRBANA]

`Zirbana` gives a .NET app typed connections to its PostgreSQL database, cache, bucket and queues. It sends jobs inside the app's own transactions, follows a stream live and lets a client read its own last write from a standby. [Zirbana](https://github.com/bsamiee/zirbana) runs the app: a team declares its backend in `backend.ts`, `backend.py`, `backend.cs` or `backend.rs`, starts it on a laptop and deploys it to Linux machines.

Download the [installation bundle](https://github.com/bsamiee/zirbana/blob/main/README.md#01-start). Add `<add key="local" value="vendor/zirbana" />` to `packageSources` in the repository's `NuGet.Config` and keep the packages in that repository. Replace `Shop` with the project folder.

```sh
mkdir -p vendor/zirbana
cp "$bundle"/nuget/*.nupkg vendor/zirbana/
(cd Shop && dotnet package add Zirbana --version "$version")
```

Use .NET 10 or later. The package brings [Npgsql](https://www.npgsql.org) from 10.0.4 on, so it fits an app with Entity Framework Core 10, and one that references Npgsql 11 keeps that. Jobs can be sent over the connection of any other driver. To develop the SDK itself, add a `ProjectReference` to `sdks/dotnet/Zirbana/Zirbana.csproj` in a checkout of the repository.

To handle jobs, test against real databases or run commands, use [Zirbana.Engine](https://github.com/bsamiee/zirbana/blob/main/sdks/dotnet/Zirbana.Engine/README.md).

## [01]-[READ]

Declare the app in `backend.ts` with the [`zirbana` package of npm](https://github.com/bsamiee/zirbana/blob/main/sdks/typescript/zirbana/README.md), or in [C#](https://github.com/bsamiee/zirbana/blob/main/sdks/dotnet/Zirbana.Definition/README.md), [Python](https://github.com/bsamiee/zirbana/blob/main/sdks/python/zirbana/README.md) or [Rust](https://github.com/bsamiee/zirbana/blob/main/crates/definition/declarations/README.md).

```ts
import { app, backend, dotnet, postgres, queue } from 'zirbana';

const shop = app('shop', dotnet('./Shop/Shop.csproj'), {
    resources: { db: postgres(), receipts: queue() },
    processes: { web: { entry: ['./Shop'], port: 8080 } },
});

export default backend('studio', shop);
```

`zirbana generate` writes `Shop/zirbana/Zirbana.g.cs` with the class `Resources` in the namespace `Zirbana.ShopApp`, named after the app `shop`. This is a whole `Program.cs`:

```csharp
using Npgsql;
using Zirbana.ShopApp;

await using NpgsqlDataSource source = NpgsqlDataSource.Create((string)Resources.Db.Read().PoolConnectionString);
await using NpgsqlCommand command = source.CreateCommand("SELECT current_database()");
Console.WriteLine(await command.ExecuteScalarAsync());
```

Run it with its database and variables. It prints `shop_db`.

```sh
zirbana exec app:shop -- dotnet run
```

- `PoolConnectionString` suits most queries. `ConnectionString` is a direct connection, for `LISTEN`, advisory locks and other session state
- `ReadConnectionString` signs in with a role that can only read
- Each of them is a `Secret`, which prints as `<hidden>`. Cast it to `string` where a driver takes it
- `Resources.Load()` reads everything the app declares, so a program can refuse to start without it
- `Resources.Db.Read(name => configuration[name])` reads from the configuration of ASP.NET Core

Apps that only read connections, such as one with a cache alone, can do without this package. The generated file then holds the types itself, and neither Npgsql nor the validator of payloads comes along.

## [02]-[SEND_JOBS]

Pass the connection with the open transaction to `SendAsync`. Its rows and the job commit together, or neither does.

```csharp
using Npgsql;
using Zirbana;
using Zirbana.ShopApp;

await using NpgsqlDataSource source = NpgsqlDataSource.Create((string)Resources.Db.Read().PoolConnectionString);
await using NpgsqlConnection connection = await source.OpenConnectionAsync();
await using NpgsqlTransaction transaction = await connection.BeginTransactionAsync();

await using NpgsqlCommand insert = new("INSERT INTO orders (id) VALUES ($1)", connection) { Parameters = { new() { Value = "A-1" } } };
await insert.ExecuteNonQueryAsync();
string id = await Resources.Receipts.Read().SendAsync(connection, new Order("A-1"), new SendOptions { Delay = TimeSpan.FromMinutes(5), Key = "A-1", KeyRetention = TimeSpan.FromDays(1) });
await transaction.CommitAsync();
Console.WriteLine($"Sent job {id}");

internal sealed record Order(string Id);
```

- Without an open transaction, the job is sent at once and stays when a later statement fails
- With Entity Framework Core, pass `context.Database.GetDbConnection()` after `BeginTransactionAsync`
- Payloads keep the property names of C#, here `Id`. Pass `JsonSerializerOptions.Web` for a handler that expects `id`
- With a schema in `message`, the sender is a `QueueSenderConnection<ReceiptsMessage>`, and `SendAsync` takes the generated `ReceiptsMessage`
- Payloads the schema refuses, such as a `null` in a list of text, throw an `ArgumentException` before PostgreSQL sees them
- `ArgumentException` states the path and the broken rule
- Payloads can nest 127 levels deep unless your `JsonSerializerOptions` state a `MaxDepth`
- With a schema, deeper payloads throw the same `ArgumentException` whatever `MaxDepth` you state
- Libraries take an `IJobSender<TMessage>`, which a queue, its sender and a stream implement
- [`Dispatch.cs`](https://github.com/bsamiee/zirbana/blob/main/examples/orders/Messaging/Dispatch.cs) sends for any app and imports none
- Trimmed apps and those compiled ahead of time pass the options of their own `JsonSerializerContext`, such as `ShopJson.Default.Options`
- Queues reserve `Key` while a job is unfinished. `KeyRetention` extends it after completion, failure or cancellation, even past payload expiry
- `Deadline` counts from the send over all attempts, waits and time in transit
- Jobs not done by their `Deadline` become dead letters with the cause `expired`
- Duplicate sends return the original job ID in the receiving database
- Forwarded sends return the outbox ID before the receiver checks for duplicates
- Streams handle records with one `Key` in order and reject `KeyRetention`, `Delay` and `Deadline`

`SignalAsync` answers the jobs of a queue that [wait for a name](https://github.com/bsamiee/zirbana/blob/main/docs/design/jobs-and-streams.md#05-workflows), once its transaction commits. It returns how many of them resume, and 0 for a queue in another database.

```csharp
await Resources.Receipts.Read().SignalAsync(connection, "approved ch_1", new { By = "ada" });
```

Jobs run at least once, so their handler has to stand a repeat. [Jobs and streams](https://github.com/bsamiee/zirbana/blob/main/docs/design/jobs-and-streams.md) explains lost commits, duplicates, retries and dead letters.

## [03]-[FOLLOW_A_STREAM]

`ReadRecordsAsync` reads a [stream](https://github.com/bsamiee/zirbana/blob/main/docs/design/jobs-and-streams.md#07-streams) live, without a worker and without a name that remembers a position. The client remembers it: each item has a `Cursor`, and reading goes on after the one it sends back. Declare `events: stream()` beside `db`, with a schema in `message` for `EventsMessage`. This endpoint pushes each record to browsers as a server-sent event:

```csharp
using System.Net.ServerSentEvents;
using System.Runtime.CompilerServices;
using Zirbana;
using Zirbana.ShopApp;

WebApplication app = WebApplication.Create(args);
app.MapGet("/events", (HttpRequest request) => TypedResults.ServerSentEvents(FollowAsync(request.Headers["Last-Event-ID"], app.Lifetime.ApplicationStopping)));
await app.RunAsync();

static async IAsyncEnumerable<SseItem<EventsMessage?>> FollowAsync(string? after, CancellationToken stopping, [EnumeratorCancellation] CancellationToken cancelled = default)
{
    await foreach (StreamItem<EventsMessage> item in Resources.Events.Read().ReadRecordsAsync(after, stopping: stopping, cancellationToken: cancelled))
    {
        yield return item switch
        {
            StreamItem<EventsMessage>.Record { Payload: var payload } => new(payload, "order") { EventId = item.Cursor },
            StreamItem<EventsMessage>.Gap => new(null, "reload") { EventId = item.Cursor },
            _ => new(null, "keepalive") { EventId = item.Cursor },
        };
    }
}
```

- `Record` has the payload with `Position`, `Id`, `Key`, `Sent` and `Headers`
- `Gap` says that records expired before this client read them, `Lost` of them. Let the client load its state anew each time
- `Lost` is `null` after the stream was made again or its database restored in place
- `Keepalive` comes after 15 seconds without a record, or after `keepalive:`. Write something at that moment, so that a dead connection ends
- New clients get a `Keepalive` at once and have a cursor from then on. With `TimeSpan.MaxValue` no other follows
- `stopping` ends the loop at the stop of the program, without an error, and the browser comes back to a copy that serves
- Without `stopping`, the host waits its `ShutdownTimeout` for open responses, 30 seconds by default
- `cancellationToken` throws an `OperationCanceledException`, which ASP.NET Core passes over only when the client is gone
- Without `after`, reading begins at the end. `from: InitialPosition.Start` begins at the oldest record, and `InitialPosition.At(1200)` at a position
- Pages that show a state first take `await events.ReadCursorAsync()` before they read its rows. Handing on both loses nothing in between
- `Payload` is read when you ask for it. One that is not of its type throws a `JsonException` there, and reading goes on
- All readers of one stream in a program share a session of PostgreSQL for notifications, and those at the same cursor share the query
- When the database goes away, the iteration ends with its exception. Browsers come back on their own with their last cursor

To handle each record once, with retries, [subscribe](https://github.com/bsamiee/zirbana/blob/main/sdks/dotnet/Zirbana.Engine/README.md#013-streams) a worker.

## [04]-[READ_YOUR_WRITES]

`ReadUrl` can lead to a standby, which shows a write a moment later. A client that has just written takes the position of its write along, for example in a cookie:

```csharp
RelationalDatabaseConnection db = Resources.Db.Read();

app.MapPost("/orders/{id}", async (string id, HttpResponse response, CancellationToken cancelled) =>
{
    await PlaceOrderAsync(id, cancelled);
    response.Cookies.Append("position", await db.CurrentPositionAsync(cancelled));
});

app.MapGet("/orders/{id}", (string id, HttpRequest request, CancellationToken cancelled) =>
    db.ReadAfterAsync(request.Cookies["position"], TimeSpan.FromMilliseconds(500), (connection, token) => FindOrderAsync(connection, id, token), cancellationToken: cancelled));
```

`ReadAfterAsync` waits up to the timeout until the standby has the write and reads there. If the standby is late, away or on another history, the read goes to the writer.

- Take the position after the commit
- Callbacks get an open `NpgsqlConnection` in a read-only transaction with one snapshot, on either server. The transaction ends with the callback
- Exceptions of the callback reach you and are not repeated on the other server
- Connections come from the pool that Npgsql keeps for each connection string
- Pass `connect:` to take connections from data sources of your own, for instance with the types of NodaTime
- Clients without a position (`null`) read from the standby at once. Text that is no position reads from the writer
- Databases without a standby give an empty position and read at once

## [05]-[CALL_PROCESSES]

Let the app request a process whose [API is declared](https://github.com/bsamiee/zirbana/blob/main/docs/design/definition.md#062-described_processes), here as OpenAPI.

```ts
import { app, backend, dotnet, openapi } from 'zirbana';

const api = app('api', dotnet('./Api/Api.csproj'), {
    processes: { web: { entry: ['./Api'], port: 8080, api: openapi('./openapi.json') } },
});
const shop = app('shop', dotnet('./Shop/Shop.csproj'), { resources: { orders: api } });

export default backend('studio', api, shop);
```

`zirbana generate` writes a client for the key `orders` into `Shop/zirbana/OrdersApi.g.cs`, with the types of the description in the namespace `Zirbana.ShopApp.OrdersApi`. A changed description is a compile error where the app relies on the former one.

```csharp
using Zirbana;
using Zirbana.ShopApp;
using Zirbana.ShopApp.OrdersApi;

using OrdersClient orders = new(Resources.Orders.Read());
try
{
    Order order = await orders.GetOrderAsync(7, tag: ["gift"]);
    Console.WriteLine(order.Id);
}
catch (ApiException<GetOrderFailure> refused) when (refused.Failure is GetOrderFailure.NotFound(var problem))
{
    Console.WriteLine(problem.Title);
}
```

| [INDEX] | [DESCRIPTION]                  | [CSHARP]                                                                                  |
| :-----: | :----------------------------- | :---------------------------------------------------------------------------------------- |
|  [01]   | Parameter, body                | Argument, `null` by default when it can be absent                                         |
|  [02]   | Form                           | Argument for each field. Files are a `Stream`, or a `FilePart` with a name and type       |
|  [03]   | One successful answer          | `Task<Order>`, `Task` without content, `Task<Stream>` for bytes                           |
|  [04]   | More successful answers        | Record with a case for each status, such as `CreateOrderResult.Accepted`                  |
|  [05]   | Documented failure             | `ApiException<GetOrderFailure>`, whose `Failure` is the case of the status                |
|  [06]   | `4XX`, `5XX`, `default`        | Case with the `Status` it had, for each status without a case of its own                  |
|  [07]   | Any other answer               | `UndocumentedAnswerException`                                                             |
|  [08]   | JSON Lines, server-sent events | `IAsyncEnumerable<T>`, `IAsyncEnumerable<SseItem<T>>`                                     |
|  [09]   | Events with names              | Record with a case for each, and `Unrecognized` with `Name` and `Data` for all others     |
|  [10]   | Events without a name          | `Default` beside named ones, with the data the description states. Alone, the data itself |

Answers are undocumented when their status, content type or content is another one than the description states: 200 in place of 201, JSON without a body, or `null` where a value is promised. Both exceptions derive from `ApiException`, an `HttpRequestException` with `StatusCode`, `Headers`, `ContentHeaders`, `Body` and `BodyText`. Lost connections stay an `HttpRequestException` without a status, or an `IOException` within a stream.

- `configure` changes a single request, as in `configure: request => request.Headers.Authorization = new("Bearer", token)`
- Headers that `configure` states replace those of the client
- `DefaultRequestHeaders` of your own `HttpClient` fill in what neither the call nor the client states
- Calls wait as long as the process takes, unless their `CancellationToken` ends them. Your own `HttpClient` brings its `Timeout`
- Each loop over a stream makes a call of its own, and leaving the loop closes its connection. Streams that break do not start again by themselves
- Lines and events in another form end the stream with an `UndocumentedAnswerException`, whose `Body` holds them
- Path arguments that are empty, `.` or `..` throw an `ArgumentException`, as they lead to the path of another call
- Optional bodies and fields of a form are left out when they are `null`
- Dispose the streams you send, and the one that a download returns
- Types have the names of the description
- Where a file needs a schema `Task` beside the one of .NET, state `using Task = System.Threading.Tasks.Task;`
- Trimmed apps and those compiled ahead of time need nothing more. `OrdersJson` has the contracts of all types for other uses

Clients made from a connection have connections of their own, so keep one for the life of the program. In ASP.NET Core, `IHttpClientFactory` can own them:

```csharp
builder.Services.AddHttpClient<OrdersClient>(static http => http.BaseAddress = new(Resources.Orders.Read().Url))
    .ConfigurePrimaryHttpMessageHandler(static () => Resources.Orders.Read().CreateHandler());
```

`CreateHandler` trusts the certificate authority of this connection, follows no redirect and keeps no cookies, also for a process without a description. Like any `HttpClient`, it asks nobody whether a certificate was revoked. Where your authority answers that, set `RevocationMode` of its `SslOptions.CertificateChainPolicy`.

In a test, pass the connection of the leased process. Without a process, override the operations that the test needs:

```csharp
internal sealed class ShippedOrders() : OrdersClient(new HttpClient())
{
    public override Task CancelOrderAsync(long id, Action<HttpRequestMessage>? configure = null, CancellationToken cancellationToken = default) =>
        Task.FromException(new ApiException<CancelOrderFailure>(new(HttpStatusCode.Conflict), new CancelOrderFailure.Conflict(new() { Title = "Shipped" })));
}
```

### [05.1]-[GRPC]

For a process with `api: grpc('./proto')`, add `Google.Protobuf`, `Grpc.Net.Client` and `Grpc.Tools` to the project. `generate` restores it and calls the compiler in its `Grpc.Tools`, so messages and clients are the official ones for the runtime of the app.

```csharp
using Grpc.Net.Client;
using Stock.V1;
using Zirbana.ShopApp;

using GrpcChannel channel = Resources.Stock.Read().CreateChannel();
Item item = await new Stock.V1.Stock.StockClient(channel).GetAsync(new() { Id = "pen" });
```

One channel serves all services of the process. Pass `configure` to change its `GrpcChannelOptions`. When the packages come from a private feed, `generate` restores them with the [build secrets](https://github.com/bsamiee/zirbana/blob/main/docs/design/builds.md) of the app.
