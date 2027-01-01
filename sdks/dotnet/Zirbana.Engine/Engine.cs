using System.Collections.ObjectModel;
using System.Diagnostics;
using System.Runtime.InteropServices;
using System.Text.Json;
using System.Text.Json.Serialization.Metadata;
using Microsoft.Win32.SafeHandles;

namespace Zirbana;

// --- [TYPES] ---------------------------------------------------------------------------

public class EngineException(string message, Exception? source = null) : Exception(message, source)
{
    internal EngineException(string subject, ProcessExitStatus status, Exception? source = null, string diagnostics = "", Operations.RunFollowInput? follow = null)
        : this($"{subject} ended with {status.Signal?.ToString() ?? $"status {status.ExitCode}"}. {(diagnostics is "" ? source?.Message ?? "It wrote the cause to standard error" : diagnostics)}", source) =>
        (ExitStatus, Diagnostics, Follow) = (status, diagnostics, follow);

    public ProcessExitStatus? ExitStatus { get; }

    public string Diagnostics { get; } = "";

    public Operations.RunFollowInput? Follow { get; }
}

internal sealed class Exchange(Process engine)
{
    internal Task<string?> ReadAsync() => engine.StandardOutput.ReadLineAsync(CancellationToken.None).AsTask();

    internal async Task WriteAsync(string line)
    {
        try
        {
            await engine.StandardInput.WriteLineAsync(line).ConfigureAwait(false);
        }
        catch (Exception ended) when (ended is IOException or ObjectDisposedException)
        {
        }
    }

    internal T Decode<T>(string line, JsonTypeInfo<T> contract)
    {
        try
        {
            return JsonSerializer.Deserialize(line, contract) ?? throw new JsonException();
        }
        catch (JsonException unread)
        {
            throw Refuse(line, unread);
        }
    }

    internal EngineException Refuse(string line, Exception? cause = null)
    {
        engine.Signal(PosixSignal.SIGTERM);
        return new($"The engine wrote a line this package cannot read: {line}", cause);
    }

    internal void Close() => engine.StandardInput.BaseStream.Dispose();

    internal Task<ProcessExitStatus> WaitAsync()
    {
        Close();
        return engine.WaitForExitStatusAsync(CancellationToken.None);
    }

    internal async Task<ProcessExitStatus> EndAsync(Task last)
    {
        using (engine)
        {
            await last.ConfigureAwait(ConfigureAwaitOptions.SuppressThrowing);
            engine.StandardOutput.Dispose();
            return await WaitAsync().ConfigureAwait(false);
        }
    }
}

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

    private Exchange Attach(string exchange)
    {
        ProcessStartInfo command = Command("internal", exchange);
        command.RedirectStandardInput = true;
        command.RedirectStandardOutput = true;
        return new(Process.Start(command)!);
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
