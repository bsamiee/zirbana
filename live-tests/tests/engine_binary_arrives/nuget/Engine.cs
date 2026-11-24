using System.Diagnostics;
using System.Runtime.InteropServices;

namespace Zirbana;

/// <summary>The engine binary this package holds under <c>runtimes/{rid}/native</c>, and its start.</summary>
public static class Engine
{
    /// <summary>The engine for this computer's portable runtime identifier, beside the program or under its <c>runtimes</c> folder.</summary>
    /// <remarks>The identifier is portable (<c>linux-arm64</c>, never <c>linux-musl-arm64</c>), since each Linux engine is one static musl build.</remarks>
    public static string Path { get; } = Found($"{(OperatingSystem.IsMacOS() ? "osx" : "linux")}-{RuntimeInformation.OSArchitecture.ToString().ToLowerInvariant()}");

    /// <summary>Starts the engine with these arguments on the caller's standard streams, and returns its exit status.</summary>
    public static int Run(params string[] arguments)
    {
        using var engine = Process.Start(new ProcessStartInfo(Path, arguments)) ?? throw new InvalidOperationException($"{Path} did not start");
        engine.WaitForExit();
        return engine.ExitCode;
    }

    private static string Found(string rid)
    {
        string[] places =
        [
            System.IO.Path.Combine(AppContext.BaseDirectory, "runtimes", rid, "native", "zirbana"),
            System.IO.Path.Combine(AppContext.BaseDirectory, "zirbana"),
        ];
        return places.FirstOrDefault(File.Exists) ?? throw new FileNotFoundException($"No engine for {rid} under {AppContext.BaseDirectory}");
    }
}
