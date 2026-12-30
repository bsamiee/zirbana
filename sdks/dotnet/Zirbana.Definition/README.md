# [ZIRBANA_DEFINITION]

`Zirbana.Definition` declares a backend in one C# file, `backend.cs`: its apps, the databases, queues and buckets they use, and the environments that run them. [Zirbana](https://github.com/bsamiee/zirbana) starts that backend on a laptop and deploys it to Linux machines. The apps themselves can be written in any language.

Install a .NET SDK, 10 or later. The file needs no project. Until the package is public, take it from the [installation bundle](https://github.com/bsamiee/zirbana/blob/main/README.md#01-start). MSBuild reads this variable as an additional package source, in your shell and when the engine evaluates the definition.

```sh
export RestoreAdditionalProjectSources="$bundle/nuget"
```

Editors restore packages on their own. For completion there, add the folder as a source once with `dotnet nuget add source "$bundle/nuget" --name zirbana`.

## [01]-[DECLARE]

Put `backend.cs` at the root of the project. Replace `<version>` with the version of your bundle. [`zirbana init`](https://github.com/bsamiee/zirbana/blob/main/docs/design/development.md#031-initialization) writes one for apps it finds.

```csharp
#:package Zirbana.Definition@<version>

using Zirbana.Definition;
using static Zirbana.Definition.Builders;

var db = Postgres(structure: "./sql", queries: "./queries", extensions: ["pg_trgm"]);
var title = Setting("Guestbook");
var api = App("api", Dotnet("./Api/Api.csproj"),
    resources: new() { ["db"] = db },
    settings: new() { ["title"] = title },
    env: new() { ["DATABASE_URL"] = db.PoolUrl, ["LABEL"] = $"{title} on {db.Host}:{db.Port}" },
    processes: new() { ["web"] = new() { Entry = ["./Api"], Port = 8080 } });
var web = Machine("web", Ssh(host: "203.0.113.7"));

return Backend("guestbook", [api, Environment("production", [web, Route(api.Processes["web"])])]).Write(args);
```

Run the commands of the engine in that folder.

```sh
zirbana up
zirbana plan production
```

- Builders take what they require first and the rest by name. Lists are collection expressions, maps are `new() { ["key"] = value }`
- `Backend`, `Environment` and `Local` take their parts as one list, in any order, before their options
- `Environment("production", [web, primary], label: "eu")` states its parts before the option `label`
- Handles come back from builders. Pass them to other builders, or read their outputs, such as `db.PoolUrl`
- Read the name of a bucket as `media.BucketValue`, as a member in C# cannot have the name of its type
- Interpolated strings keep their outputs until the program runs. Plain values in them become text at once
- `Setting`, `Base64` and `LocalValue` take text with a private part as `Private($"{db.User}:{db.Password}")`, and count as private then
- `message` of a queue or stream takes its JSON Schema as a `JsonNode`, from `JsonNode.Parse` or as `JsonSchemaExporter` returns it
- `api.Resource(db)` and `api.Setting(title)` take what one app has, when more than one app holds the same declaration
- Options with more than one type accept each of them as it is, such as `Ready.Http("/")`, `ProcessRun.Manual` or `"./sql"`
- Name the record where an option has more than one type, as in `new Structure { Folder = "./sql" }`. Elsewhere `new()` is enough
- `Json` and `Toml` take data: `Json(new() { ["hosts"] = [db.Host, "localhost"], ["retries"] = 3 })`
- Build arguments take data as `Json(new PublicTree { ["hosts"] = [db.Host] })`. Any other data counts as private, also a public value alone
- `Output("route:api.example.com", Property.Host)` reads a field by the address of its object. Build arguments take what is public for every kind
- `env` of a build takes no `Secret` and no credential such as `db.Password`, as everybody who has the image can read it. Pass them in `secrets`
- `env` of a process, a container or a daemon also takes a `Dictionary<string, PublicExpression>`, so it can share one with a build
- Suppliers such as `Aws` and `Cloudflare` have builders of their own, as in `Cloudflare.R2("state")`
- Write `System.Environment.GetEnvironmentVariable`, as `Environment` alone is the builder here

`Write` hands the document to the engine. Without its folder in `args` it prints the document, which any command takes with [`--definition -`](https://github.com/bsamiee/zirbana/blob/main/docs/design/definition.md#011-compiled_definitions).

## [02]-[SEVERAL_FILES]

Move declarations into static classes and include their files, with .NET SDK 10.0.300 or later. Errors name the file and line of the builder call.

```csharp
#!/usr/bin/env dotnet
#:package Zirbana.Definition@<version>
#:include Backend/*.cs
```

## [03]-[NEIGHBORS]

.NET applies some files of a folder to everything in and below it.

| [INDEX] | [FILE]                           | [EFFECT]                             | [ANSWER]                                               |
| :-----: | :------------------------------- | :----------------------------------- | :----------------------------------------------------- |
|  [01]   | Project in this folder or above  | Compiles `backend.cs` into the app   | `<Compile Remove="backend.cs" />` in an item group     |
|  [02]   | `Directory.Packages.props`       | Refuses a version in `#:package`     | `#:property ManagePackageVersionsCentrally=false`      |
|  [03]   | `Directory.Build.props`          | Sets properties of the definition    | `#:property <Name>=<value>` for one it cannot take     |
|  [04]   | `NuGet.Config` with a source map | Hides packages of an unmapped source | Mapping of `Zirbana.Definition` to the bundle's source |
