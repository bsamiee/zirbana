# [ZIRBANA]

Typed connections and settings for a .NET 10 or later app that runs in a Zirbana backend, and jobs sent in its own PostgreSQL transactions. Use [Zirbana.Engine](../Zirbana.Engine/) to run queue handlers, test against real databases and operate the backend.

Add a `ProjectReference` to `sdks/dotnet/Zirbana/Zirbana.csproj` in the checkout. The package has no dependencies.

## [01]-[APP_ACCESS]

`zirbana generate` writes `Resources` in the app's root namespace from its declaration in `backend.ts` or `backend.py`. For a project with `RootNamespace` set to `Shop` and a database named `db`, install Npgsql and import both namespaces.

```csharp
using Npgsql;
using Shop;

await using var source = NpgsqlDataSource.Create(Resources.Db.Read().PoolConnectionString);
```

- `Resources.Load()` reads everything the app declares. `ResourceException` lists one `Fault` per variable missing or malformed
- `Resources.Db.Read(name => configuration[name])` reads from ASP.NET Core configuration
- `ConnectionString` is direct, `PoolConnectionString` goes through the transaction pool and `ReadConnectionString` uses the read-only role
- `Secret` converts to `string` for a driver and prints as `<hidden>`

Without a reference, the generated file includes its own connection types. They read the same values and work with no other package.

## [02]-[JOBS]

`SendAsync` writes a job on the connection it receives. A job sent inside a transaction commits with the rows of that transaction.

```csharp
await using NpgsqlConnection connection = await source.OpenConnectionAsync();
await using NpgsqlTransaction transaction = await connection.BeginTransactionAsync();
await using (NpgsqlCommand insert = new("INSERT INTO orders (id) VALUES ($1)", connection) { Parameters = { new() { Value = order.Id } } })
{
    await insert.ExecuteNonQueryAsync();
}

string id = await Resources.Receipts.Read().SendAsync(connection, order);
await transaction.CommitAsync();
```

- With Entity Framework Core, pass `context.Database.GetDbConnection()` inside `BeginTransactionAsync`
- `SendOptions` takes a `Key` that suppresses duplicates of an unfinished job, a `Delay` and `Headers`
- Pass `JsonSerializerOptions`, or a source-generated `JsonTypeInfo<T>` in an app that is trimmed or compiled ahead of time
- The current `Activity` goes along as `traceparent`, so the handler continues its trace in any language
