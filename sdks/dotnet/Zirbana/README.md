# [ZIRBANA]

`Zirbana` gives a .NET app typed connections to its PostgreSQL database, cache, bucket and queues, and sends jobs inside the app's own transactions. [Zirbana](https://github.com/bsamiee/zirbana) runs the app: a team declares its backend in `backend.ts` or `backend.py`, starts it on a laptop and deploys it to Linux machines. The package needs .NET 10 or later and has no dependencies. Database access takes a driver such as Npgsql.

```sh
dotnet add package Zirbana
```

No version is on NuGet before the first release. Until then, add a `ProjectReference` to `sdks/dotnet/Zirbana/Zirbana.csproj` in a checkout of the repository.

To handle jobs, test against real databases or run Zirbana from a program, use [Zirbana.Engine](https://github.com/bsamiee/zirbana/blob/main/sdks/dotnet/Zirbana.Engine/README.md).

## [01]-[APP_ACCESS]

Declare the app in `backend.ts`, which needs the [`zirbana` package of npm](https://github.com/bsamiee/zirbana/blob/main/sdks/typescript/zirbana/README.md). [Python](https://github.com/bsamiee/zirbana/blob/main/sdks/python/zirbana/README.md) works too.

```ts
import { app, backend, dotnet, postgres, queue } from 'zirbana';

const shop = app('shop', dotnet('./Shop/Shop.csproj'), {
    resources: { db: postgres(), receipts: queue() },
    processes: { web: { entry: ['./Shop'], port: 8080 } },
});

export default backend('studio', shop);
```

`zirbana generate` then writes `Shop/zirbana/Zirbana.g.cs` with the class `Resources` in the root namespace of the project. With Npgsql installed, this is a whole `Program.cs`:

```csharp
using Npgsql;
using Shop;

await using NpgsqlDataSource source = NpgsqlDataSource.Create(Resources.Db.Read().PoolConnectionString);
await using NpgsqlCommand command = source.CreateCommand("SELECT current_database()");
Console.WriteLine(await command.ExecuteScalarAsync());
```

Run it with its database and variables. It prints `shop_db`.

```sh
npx zirbana exec app:shop -- dotnet run --project Shop
```

- `PoolConnectionString` goes through a transaction pool and suits most queries. `ConnectionString` is direct, for `LISTEN`, advisory locks and other session state
- `ReadConnectionString` signs in with a role that can only read
- `Resources.Load()` reads everything the app declares, so a program can refuse to start without it
- `ResourceException` holds one `Fault` for each variable that is missing or malformed
- `Resources.Db.Read(name => configuration[name])` reads from the configuration of ASP.NET Core
- `Secret` converts to `string` for a driver and prints as `<hidden>`

Apps that only read connections can do without this package. The generated file then holds the types itself. Reference the package to send jobs, to use fixtures or to share the connection types with another library.

## [02]-[JOBS]

Pass the connection with the open transaction to `SendAsync`. Its rows and the job commit together, or neither does.

```csharp
using Npgsql;
using Shop;
using Zirbana;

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

If the connection is lost during the commit, look for the row before you repeat the transaction. When it is there, the job is too.

- Outside a transaction, the job is sent at once and stays when a later statement fails
- With Entity Framework Core, pass `context.Database.GetDbConnection()` after `BeginTransactionAsync`
- `Key` in `SendOptions` adds no second job while one with that key waits or runs. On a stream, records with one key are handled in order
- Payloads keep the property names of C#, here `Id`. Pass `JsonSerializerOptions.Web` for a handler that expects `id`
- Apps that are trimmed or compiled ahead of time pass a source-generated `JsonTypeInfo<T>`
- Handlers in any language continue the trace of `Activity.Current`

Jobs run at least once, so their handler has to stand a repeat. [Jobs and streams](https://github.com/bsamiee/zirbana/blob/main/docs/design/jobs-and-streams.md) explains delivery, retries and dead letters.
