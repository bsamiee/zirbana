using System.Collections.ObjectModel;
using System.Diagnostics;
using System.Runtime.InteropServices;

namespace Zirbana;

// --- [TYPES] ---------------------------------------------------------------------------

public sealed class EngineException(string message, Exception? source = null) : Exception(message, source);

public sealed partial class Engine
{
    private static readonly TimeSpan Held = TimeSpan.FromSeconds(1);

    public string Directory { get; init; } = "";

    public IReadOnlyDictionary<string, string> Environment { get; init; } = ReadOnlyDictionary<string, string>.Empty;

    public string Executable
    {
        get => field ??= PackagedExecutable();
        init;
    }

    public ProcessStartInfo Command(params IEnumerable<string> arguments)
    {
        ProcessStartInfo command = new(Executable, arguments) { WorkingDirectory = Directory };
        foreach ((string name, string value) in Environment)
        {
            command.Environment[name] = value;
        }

        return command;
    }

    public async Task<ProcessTextOutput> RunAsync(IEnumerable<string> arguments, CancellationToken cancellationToken = default)
    {
        cancellationToken.ThrowIfCancellationRequested();
        using Microsoft.Win32.SafeHandles.SafeFileHandle input = File.OpenNullHandle();
        ProcessStartInfo command = Command(arguments);
        (command.StandardInputHandle, command.RedirectStandardOutput, command.RedirectStandardError) = (input, true, true);
        using Process engine = Process.Start(command)!;
        using CancellationTokenRegistration interruption = cancellationToken.Register(() => engine.Signal(PosixSignal.SIGTERM));
        using CancellationTokenSource stopped = new();
        Task<string> output = TextAsync(engine.StandardOutput, stopped.Token);
        Task<string> error = TextAsync(engine.StandardError, stopped.Token);
        ProcessExitStatus ended = await engine.WaitForExitStatusAsync(CancellationToken.None).ConfigureAwait(false);
        stopped.CancelAfter(cancellationToken.IsCancellationRequested ? Held : Timeout.InfiniteTimeSpan);
        string reported = await error.ConfigureAwait(false);
        return ended.ExitCode is 0 || !cancellationToken.IsCancellationRequested
            ? new ProcessTextOutput(ended, await output.ConfigureAwait(false), reported, engine.Id)
            : throw new OperationCanceledException(reported, cancellationToken);
    }

    private static async Task<string> TextAsync(StreamReader stream, CancellationToken stopped)
    {
        using MemoryStream read = new();
        await stream.BaseStream.CopyToAsync(read, stopped).ConfigureAwait(ConfigureAwaitOptions.SuppressThrowing);
        return stream.CurrentEncoding.GetString(read.GetBuffer(), 0, (int)read.Length);
    }

    private Process Attach(string exchange)
    {
        ProcessStartInfo command = Command("internal", exchange);
        (command.RedirectStandardInput, command.RedirectStandardOutput) = (true, true);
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

    private static string PackagedExecutable()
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
