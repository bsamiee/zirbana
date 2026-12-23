using System.Diagnostics;
using System.Runtime.InteropServices;

namespace Zirbana;

// --- [OPERATIONS] ----------------------------------------------------------------------

public static class Engine
{
    public static string Path =>
        (AppContext.GetData("NATIVE_DLL_SEARCH_DIRECTORIES") is string directories ? directories : string.Empty)
        .Split(System.IO.Path.PathSeparator, StringSplitOptions.RemoveEmptyEntries)
        .Append(AppContext.BaseDirectory)
        .Select(static directory => System.IO.Path.Join(directory, "zirbana"))
        .FirstOrDefault(File.Exists)
        ?? throw new FileNotFoundException($"No engine for {RuntimeInformation.RuntimeIdentifier} under {AppContext.BaseDirectory}");

    public static int Run(params string[] arguments) => Process.Run(Path, arguments).ExitCode;

    public static Task<ProcessTextOutput> CaptureAsync(
        IEnumerable<string> arguments,
        string? directory = null,
        string? executable = null,
        CancellationToken cancellationToken = default)
    {
        ProcessStartInfo start = new(executable ?? Path, arguments)
        {
            WorkingDirectory = directory ?? string.Empty,
            RedirectStandardOutput = true,
            RedirectStandardError = true
        };
        return Process.RunAndCaptureTextAsync(start, cancellationToken);
    }
}
