# [ZIRBANA]

Operate a backend from .NET 11 or later. The package holds the engine for macOS and Linux. Write the definition in `backend.ts` or `backend.py` and use `zirbana generate` to write the C# app's typed connections and settings.

```sh
dotnet add package Zirbana
```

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
