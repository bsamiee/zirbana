# [ZIRBANA]

Operate a backend from .NET using the native engine packaged for macOS and Linux. Define the backend in `backend.ts` or `backend.py` and let the engine generate its C# application interfaces.

## [01]-[OPERATE]

Add the `Zirbana` NuGet package to a .NET 11 project. Capture a plan for the environment named `production`.

```csharp
using System.Diagnostics;
using Zirbana;

ProcessTextOutput report = await Engine.CaptureAsync(
    ["plan", "production", "--json"],
    directory: "/srv/studio");
```

`CaptureAsync` returns the native `ProcessTextOutput` with separate output, diagnostics and exit status. Pass a cancellation token when the caller owns the operation's lifetime. Supply `executable` to select an installed engine explicitly.

Use `Engine.Run(args)` for a CLI entry point that inherits the console and returns the engine's exit code.
