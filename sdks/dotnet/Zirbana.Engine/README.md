# [ZIRBANA_ENGINE]

Operate a backend from .NET 11 or later. The package holds the engine for macOS and Linux. Write the definition in `backend.ts` or `backend.py`. Apps read their connections through [Zirbana](../Zirbana/).

To use a checkout, add a `ProjectReference` to `sdks/dotnet/Zirbana.Engine/Zirbana.Engine.csproj`. Build `zirbana` from the [repository root](../../../README.md#02-run) and set `Executable` to the absolute path of `target/debug/zirbana`.

## [01]-[OPERATE]

```csharp
using System.Text.Json;
using Zirbana;

Engine engine = new() { Directory = "/srv/studio" };
var plan = await engine.RunAsync(["plan", "production", "--json"]);
if (plan.ExitStatus.ExitCode != 0) throw new InvalidOperationException(plan.StandardError);
using JsonDocument document = JsonDocument.Parse(plan.StandardOutput);
```

- `RunAsync` returns a `ProcessTextOutput` with both output streams and the exit status, and takes a cancellation token
- `Start` returns a `Process` on the console's own streams, for logs and interactive commands
- `Environment` adds variables to this process's own, and `Executable` selects another engine
