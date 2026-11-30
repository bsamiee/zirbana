using System.Diagnostics;
using System.Runtime.InteropServices;

namespace Zirbana;

// --- [OPERATIONS] ----------------------------------------------------------------------

public static class Engine
{
    public static string Path { get; } = Found($"{(OperatingSystem.IsMacOS() ? "osx" : "linux")}-{RuntimeInformation.OSArchitecture.ToString().ToLowerInvariant()}");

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
