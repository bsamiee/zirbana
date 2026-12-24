using System.Collections.ObjectModel;
using System.Diagnostics;
using System.Runtime.InteropServices;

namespace Zirbana;

// --- [TYPES] ---------------------------------------------------------------------------

public sealed class Engine
{
    public string Directory { get; init; } = string.Empty;

    public IReadOnlyDictionary<string, string> Environment { get; init; } = ReadOnlyDictionary<string, string>.Empty;

    public string Executable
    {
        get => field ??= PackagedExecutable();
        init;
    }

    public Process Start(params IEnumerable<string> arguments) =>
        Process.Start(Command(arguments)) ?? throw new InvalidOperationException($"{Executable} started no process");

    public async Task<ProcessTextOutput> RunAsync(IEnumerable<string> arguments, CancellationToken cancellationToken = default)
    {
        using Microsoft.Win32.SafeHandles.SafeFileHandle input = File.OpenNullHandle();
        ProcessStartInfo command = Command(arguments);
        command.StandardInputHandle = input;
        command.RedirectStandardOutput = true;
        command.RedirectStandardError = true;
        return await Process.RunAndCaptureTextAsync(command, cancellationToken).ConfigureAwait(false);
    }

    private ProcessStartInfo Command(IEnumerable<string> arguments)
    {
        ProcessStartInfo command = new(Executable, arguments) { WorkingDirectory = Directory };
        foreach ((string name, string value) in Environment)
        {
            command.Environment[name] = value;
        }

        return command;
    }

    private static string PackagedExecutable()
    {
        string executable = (AppContext.GetData("NATIVE_DLL_SEARCH_DIRECTORIES") as string ?? string.Empty)
            .Split(Path.PathSeparator, StringSplitOptions.RemoveEmptyEntries)
            .Append(AppContext.BaseDirectory)
            .Select(static directory => Path.Join(directory, "zirbana"))
            .FirstOrDefault(File.Exists)
            ?? throw new FileNotFoundException($"No engine for {RuntimeInformation.RuntimeIdentifier} under {AppContext.BaseDirectory}");
        if (!OperatingSystem.IsWindows())
        {
            UnixFileMode mode = File.GetUnixFileMode(executable);
            if ((mode & UnixFileMode.UserExecute) == 0)
            {
                File.SetUnixFileMode(executable, mode | UnixFileMode.UserExecute);
            }
        }

        return executable;
    }
}
