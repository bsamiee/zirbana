using System.Collections.ObjectModel;
using System.Diagnostics;
using System.Runtime.InteropServices;
using Microsoft.Win32.SafeHandles;

namespace Zirbana;

// --- [TYPES] ---------------------------------------------------------------------------

public class EngineException(string message, Exception? source = null) : Exception(message, source);

public sealed partial class Engine
{
    public string Directory { get; init; } = "";

    public IReadOnlyDictionary<string, string> Environment { get; init; } = ReadOnlyDictionary<string, string>.Empty;

    public string Executable
    {
        get => field ??= FindExecutable();
        init;
    }

    public ProcessStartInfo Command(params IEnumerable<string> arguments)
    {
        ProcessStartInfo command = new(Executable, arguments) { WorkingDirectory = Directory };
        foreach ((string name, string value) in Environment) command.Environment[name] = value;
        return command;
    }

    public async Task<ProcessTextOutput> RunAsync(IEnumerable<string> arguments, CancellationToken cancellationToken = default)
    {
        cancellationToken.ThrowIfCancellationRequested();
        using SafeFileHandle input = File.OpenNullHandle();
        ProcessStartInfo command = Command(arguments);
        command.StandardInputHandle = input;
        command.RedirectStandardOutput = true;
        command.RedirectStandardError = true;
        using Process engine = Process.Start(command)!;
        await using CancellationTokenRegistration interruption = cancellationToken.Register(() => engine.Signal(PosixSignal.SIGTERM));
        using CancellationTokenSource stopped = new();
        Task<string> output = ReadOutputAsync(engine.StandardOutput, stopped.Token);
        Task<string> error = ReadOutputAsync(engine.StandardError, stopped.Token);
        ProcessExitStatus ended = await engine.WaitForExitStatusAsync(CancellationToken.None).ConfigureAwait(false);
        stopped.CancelAfter(cancellationToken.IsCancellationRequested ? TimeSpan.FromSeconds(1) : Timeout.InfiniteTimeSpan);
        string returned = await output.ConfigureAwait(false);
        string reported = await error.ConfigureAwait(false);
        return ended.ExitCode is 0 || !cancellationToken.IsCancellationRequested
            ? new ProcessTextOutput(ended, returned, reported, engine.Id)
            : throw new OperationCanceledException(reported, cancellationToken);
    }

    private static async Task<string> ReadOutputAsync(StreamReader stream, CancellationToken stopped)
    {
        using MemoryStream buffer = new();
        await stream.BaseStream.CopyToAsync(buffer, stopped).ConfigureAwait(ConfigureAwaitOptions.SuppressThrowing);
        return stream.CurrentEncoding.GetString(buffer.GetBuffer(), 0, (int)buffer.Length);
    }

    private Process Attach(string exchange)
    {
        ProcessStartInfo command = Command("internal", exchange);
        command.RedirectStandardInput = true;
        command.RedirectStandardOutput = true;
        return Process.Start(command)!;
    }

    internal static async Task<ProcessExitStatus> EndAsync(Process engine)
    {
        using (engine)
        {
            engine.StandardInput.BaseStream.Dispose();
            engine.StandardOutput.Dispose();
            return await engine.WaitForExitStatusAsync(CancellationToken.None).ConfigureAwait(false);
        }
    }

    private static string FindExecutable()
    {
        string executable = (AppContext.GetData("NATIVE_DLL_SEARCH_DIRECTORIES") as string ?? "")
            .Split(Path.PathSeparator, StringSplitOptions.RemoveEmptyEntries)
            .Append(AppContext.BaseDirectory)
            .Select(static directory => Path.Join(directory, "zirbana"))
            .FirstOrDefault(File.Exists)
            ?? throw new FileNotFoundException($"No engine for {RuntimeInformation.RuntimeIdentifier} under {AppContext.BaseDirectory}");
        if (!OperatingSystem.IsWindows() && File.GetUnixFileMode(executable) is var mode && !mode.HasFlag(UnixFileMode.UserExecute))
        {
            File.SetUnixFileMode(executable, mode | UnixFileMode.UserExecute);
        }

        return executable;
    }
}
