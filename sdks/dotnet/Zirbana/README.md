# [ZIRBANA]

`Zirbana` gives a .NET app typed connections to its PostgreSQL database, cache, bucket and queues, and sends jobs inside the app's own transactions. [Zirbana](https://github.com/bsamiee/zirbana) runs the app: a team declares its backend in `backend.ts`, `backend.py` or `backend.cs`, starts it on a laptop and deploys it to Linux machines.

Download the [installation bundle](https://github.com/bsamiee/zirbana/blob/main/README.md#01-start). Add `<add key="local" value="vendor/zirbana" />` to `packageSources` in the repository's `NuGet.Config` and keep the packages in that repository. Replace `Shop` with the project folder.

```sh
mkdir -p vendor/zirbana
cp "$bundle"/nuget/*.nupkg vendor/zirbana/
(cd Shop && dotnet package add Zirbana --version "$version")
```

Use .NET 10 or later and a PostgreSQL driver such as Npgsql. To develop the SDK itself, add a `ProjectReference` to `sdks/dotnet/Zirbana/Zirbana.csproj` in a checkout of the repository.

To handle jobs, test against real databases or run commands, use [Zirbana.Engine](https://github.com/bsamiee/zirbana/blob/main/sdks/dotnet/Zirbana.Engine/README.md).

## [01]-[READ]

Declare the app in `backend.ts` with the [`zirbana` package of npm](https://github.com/bsamiee/zirbana/blob/main/sdks/typescript/zirbana/README.md), or in [C#](https://github.com/bsamiee/zirbana/blob/main/sdks/dotnet/Zirbana.Definition/README.md) or [Python](https://github.com/bsamiee/zirbana/blob/main/sdks/python/zirbana/README.md).

```ts
import { app, backend, dotnet, postgres, queue } from 'zirbana';

const shop = app('shop', dotnet('./Shop/Shop.csproj'), {
    resources: { db: postgres(), receipts: queue() },
    processes: { web: { entry: ['./Shop'], port: 8080 } },
});

export default backend('studio', shop);
```

`zirbana generate` writes `Shop/zirbana/Zirbana.g.cs` with the class `Resources` in the namespace `Zirbana.ShopApp`, named after the app `shop`. With Npgsql installed, this is a whole `Program.cs`:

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

Apps that only read connections can do without this package, as the generated file then holds the types itself.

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
- Payloads that the schema refuses throw a `JsonException` with path and reason before PostgreSQL sees them, as for a `null` in a list of text
- Libraries take an `IJobSender<ReceiptsMessage>`, which a queue, its sender and a stream implement
- Trimmed apps and those compiled ahead of time pass the options of their own `JsonSerializerContext`, such as `ShopJson.Default.Options`
- Queues reserve `Key` while a job is unfinished. `KeyRetention` extends it after completion, failure or cancellation, even past payload expiry
- Duplicate sends return the original job ID in the receiving database
- Forwarded sends return the outbox ID before the receiver checks for duplicates
- Streams handle records with one `Key` in order and reject `KeyRetention`

`SignalAsync` answers the jobs of a queue that [wait for a name](https://github.com/bsamiee/zirbana/blob/main/docs/design/jobs-and-streams.md#05-workflows), once its transaction commits. It returns how many of them resume, and 0 for a queue in another database.

```csharp
await Resources.Receipts.Read().SignalAsync(connection, "approved ch_1", new { By = "ada" });
```

Jobs run at least once, so their handler has to stand a repeat. [Jobs and streams](https://github.com/bsamiee/zirbana/blob/main/docs/design/jobs-and-streams.md) explains lost commits, duplicates, retries and dead letters.
