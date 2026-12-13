using System.Diagnostics;
using System.Runtime.InteropServices;

namespace Zirbana;

// --- [OPERATIONS] ----------------------------------------------------------------------

public static class Engine
{
    public static string Path { get; } =
        (AppContext.GetData("NATIVE_DLL_SEARCH_DIRECTORIES") as string ?? "")
        .Split(System.IO.Path.PathSeparator, StringSplitOptions.RemoveEmptyEntries)
        .Append(AppContext.BaseDirectory)
        .Select(static directory => System.IO.Path.Join(directory, "zirbana"))
        .FirstOrDefault(File.Exists)
        ?? throw new FileNotFoundException($"No engine for {RuntimeInformation.RuntimeIdentifier} under {AppContext.BaseDirectory}");

    public static int Run(params string[] arguments)
    {
        using var engine = Process.Start(new ProcessStartInfo(Path, arguments)) ?? throw new InvalidOperationException($"{Path} did not start");
        engine.WaitForExit();
        return engine.ExitCode;
    }
}
