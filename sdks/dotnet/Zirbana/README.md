# [ZIRBANA]

Typed connections and settings for a .NET 10 or later app that runs in a Zirbana backend. Use [Zirbana.Engine](../Zirbana.Engine/) to operate the backend from .NET.

To share connection types with another library, add a `ProjectReference` to `sdks/dotnet/Zirbana/Zirbana.csproj` in the checkout.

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

Without a reference, the generated file includes its own connection types.
