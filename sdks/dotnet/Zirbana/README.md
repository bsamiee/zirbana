# [ZIRBANA]

Typed connections and settings for a .NET 8 or later app that runs in a Zirbana backend. Install [Zirbana.Engine](https://www.nuget.org/packages/Zirbana.Engine) to operate the backend from .NET.

```sh
dotnet add package Zirbana
```

`zirbana generate` writes `Resources` into the app from its declaration in `backend.ts` or `backend.py`.

```csharp
using Npgsql;

await using var source = NpgsqlDataSource.Create(Resources.Db.Read().PoolConnectionString);
```

- `Resources.Load()` reads everything the app declares. `ResourceException` lists one `Fault` per variable missing or malformed
- `Resources.Db.Read(name => configuration[name])` reads from ASP.NET Core configuration
- `ConnectionString` is direct, `PoolConnectionString` goes through the transaction pool and `ReadConnectionString` uses the read-only role
- `Secret` converts to `string` for a driver and prints as `<hidden>`

Generated files work without this package. Add it when a library of yours accepts a connection such as `RelationalDatabaseConnection`.
