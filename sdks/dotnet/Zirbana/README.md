# [ZIRBANA]

`Zirbana` gives a .NET app typed connections to its PostgreSQL database, cache, bucket and queues, and sends jobs inside the app's own transactions. [Zirbana](https://github.com/bsamiee/zirbana) runs the app: a team declares its backend in `backend.ts` or `backend.py`, starts it on a laptop and deploys it to Linux machines.

```sh
dotnet add package Zirbana
```

It needs .NET 10 or later, and a driver such as Npgsql, as it holds none. No version is on NuGet before the first release. Until then, add a `ProjectReference` to `sdks/dotnet/Zirbana/Zirbana.csproj` in a checkout of the repository.

To handle jobs, test against real databases or run commands, use [Zirbana.Engine](https://github.com/bsamiee/zirbana/blob/main/sdks/dotnet/Zirbana.Engine/README.md).

## [01]-[READ]

Declare the app in `backend.ts` with the [`zirbana` package of npm](https://github.com/bsamiee/zirbana/blob/main/sdks/typescript/zirbana/README.md), or in [Python](https://github.com/bsamiee/zirbana/blob/main/sdks/python/zirbana/README.md).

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

await using NpgsqlDataSource source = NpgsqlDataSource.Create(Resources.Db.Read().PoolConnectionString);
await using NpgsqlCommand command = source.CreateCommand("SELECT current_database()");
Console.WriteLine(await command.ExecuteScalarAsync());
```

Run it with its database and variables. It prints `shop_db`.

```sh
npx zirbana exec app:shop -- dotnet run --project Shop
```

- `PoolConnectionString` suits most queries. `ConnectionString` is a direct connection, for `LISTEN`, advisory locks and other session state
- `ReadConnectionString` signs in with a role that can only read
- `Resources.Load()` reads everything the app declares, so a program can refuse to start without it
- `Resources.Db.Read(name => configuration[name])` reads from the configuration of ASP.NET Core

Apps that only read connections can do without this package, as the generated file then holds the types itself.

## [02]-[SEND_JOBS]

Pass the connection with the open transaction to `SendAsync`. Its rows and the job commit together, or neither does.

```csharp
using Npgsql;
using Zirbana;
using Zirbana.ShopApp;

await using NpgsqlDataSource source = NpgsqlDataSource.Create(Resources.Db.Read().PoolConnectionString);
await using NpgsqlConnection connection = await source.OpenConnectionAsync();
await using NpgsqlTransaction transaction = await connection.BeginTransactionAsync();

await using NpgsqlCommand insert = new("INSERT INTO orders (id) VALUES ($1)", connection) { Parameters = { new() { Value = "A-1" } } };
await insert.ExecuteNonQueryAsync();
string id = await Resources.Receipts.Read().SendAsync(connection, new Order("A-1"), new SendOptions { Delay = TimeSpan.FromMinutes(5) });
await transaction.CommitAsync();
Console.WriteLine($"Sent job {id}");

internal sealed record Order(string Id);
```

- Without an open transaction, the job is sent at once and stays when a later statement fails
- With Entity Framework Core, pass `context.Database.GetDbConnection()` after `BeginTransactionAsync`
- Payloads keep the property names of C#, here `Id`. Pass `JsonSerializerOptions.Web` for a handler that expects `id`
- When a queue declares a `message`, its connection is a `MessageConnection<QueueSenderConnection, Order>`, and `SendAsync` takes an `Order` alone
- Trimmed apps and those compiled ahead of time pass the options of their own `JsonSerializerContext`, such as `ShopJson.Default.Options`
- Streams take records with the same call. Records with one `Key` are handled one after another

`SignalAsync` answers the jobs of a queue that [wait for a name](https://github.com/bsamiee/zirbana/blob/main/docs/design/jobs-and-streams.md#05-workflows), once its transaction commits. It returns how many of them resume, and 0 for a queue in another database.

```csharp
await Resources.Receipts.Read().SignalAsync(connection, "approved ch_1", new { By = "ada" });
```

Jobs run at least once, so their handler has to stand a repeat. [Jobs and streams](https://github.com/bsamiee/zirbana/blob/main/docs/design/jobs-and-streams.md) explains lost commits, duplicates, retries and dead letters.
