using System.Diagnostics;
using System.Runtime.InteropServices;
using System.Text;
using System.Text.Json;
using System.Text.Json.Serialization;

using Zirbana.Operations;

// --- [TYPES] ---------------------------------------------------------------------------

namespace Zirbana.Operations
{
    public sealed class Operation<TInput, TOutput>
    {
        internal string Name { get; }

        internal Operation(string name) => Name = name;
    }

    [JsonConverter(typeof(OptionalConverter<>))]
    public readonly record struct Optional<T>
    {
        public bool IsSet { get; }

        public T Value { get; }

        public Optional(T value) => (IsSet, Value) = (true, value);

        public static implicit operator Optional<T>(T value) => new(value);
    }

    public sealed class OptionalConverter<T> : JsonConverter<Optional<T>>
    {
        public override Optional<T> Read(ref Utf8JsonReader reader, Type typeToConvert, JsonSerializerOptions options)
            => new(JsonSerializer.Deserialize(ref reader, options.GetTypeInfo<T>())!);

        public override void Write(Utf8JsonWriter writer, Optional<T> value, JsonSerializerOptions options)
            => JsonSerializer.Serialize(writer, value.Value, options.GetTypeInfo<T>());
    }

    public abstract class AlternativeClassifier<T> : JsonTypeClassifierFactory<T>
    {
        protected abstract Type? Select(JsonElement value);

        protected static bool HasMember(JsonElement value, string name, string expected)
            => value.TryGetProperty(name, out JsonElement member) && member.GetRawText() == expected;

        public override JsonTypeClassifier CreateJsonClassifier(JsonTypeClassifierContext context, JsonSerializerOptions options) => (ref Utf8JsonReader reader) =>
        {
            using JsonDocument document = JsonDocument.ParseValue(ref reader);
            return Select(document.RootElement);
        };
    }
}

namespace Zirbana
{
    public sealed class OperationException : EngineException
    {
        internal OperationException(string operation, ProcessExitStatus exitStatus, string diagnostics, RunFollowInput? follow, Exception source)
            : base($"Operation {operation} ended with {exitStatus} before returning a result{(string.IsNullOrWhiteSpace(diagnostics) ? "" : $"\n{diagnostics.TrimEnd()}")}", source)
            => (Operation, ExitStatus, Diagnostics, Follow) = (operation, exitStatus, diagnostics, follow);

        public string Operation { get; }

        public ProcessExitStatus ExitStatus { get; }

        public string Diagnostics { get; }

        public RunFollowInput? Follow { get; }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

namespace Zirbana
{
    public sealed partial class Engine
    {
        public async Task<OperationResult<TOutput>> InvokeAsync<TInput, TOutput>(
            Operation<TInput, TOutput> operation, TInput input, IProgress<Progress>? progress = null, Backend? definition = null, CancellationToken cancellationToken = default)
        {
            cancellationToken.ThrowIfCancellationRequested();
            ProcessStartInfo command = Command("--progress", progress is null ? "none" : "json", "internal", "operation", operation.Name);
            (command.RedirectStandardInput, command.RedirectStandardOutput, command.RedirectStandardError) = (true, true, true);
            using System.Diagnostics.Process engine = System.Diagnostics.Process.Start(command)!;
            await using CancellationTokenRegistration interruption = cancellationToken.Register(() => engine.Signal(PosixSignal.SIGTERM));
            Task<string> output = engine.StandardOutput.ReadToEndAsync();
            Task<(string, RunFollowInput?)> errors = ReadProgressAsync(engine.StandardError, progress, input switch
            {
                RunFollowInput initial => initial,
                RunCancelInput cancel => new() { Id = cancel.Id, Environment = cancel.Environment, After = cancel.After },
                RunResumeInput resume => new() { Id = resume.Id, Environment = resume.Environment, After = resume.After },
                _ => null,
            }, cancellationToken);
            string stdout;
            string stderr;
            RunFollowInput? follow;
            ProcessExitStatus ended;
            Exception? interrupted = null;
            try
            {
                try
                {
                    await using System.IO.Stream writer = engine.StandardInput.BaseStream;
                    await JsonSerializer.SerializeAsync(writer, input, OperationJson.Default.Options.GetTypeInfo<TInput>(), cancellationToken).ConfigureAwait(false);
                    if (definition is not null)
                    {
                        await writer.WriteAsync("\n"u8.ToArray(), cancellationToken).ConfigureAwait(false);
                        await JsonSerializer.SerializeAsync(writer, definition, OperationJson.Default.Options.GetTypeInfo<Backend>(), cancellationToken).ConfigureAwait(false);
                    }
                }
                catch (Exception cause) when (cause is IOException || cause is OperationCanceledException && cancellationToken.IsCancellationRequested)
                {
                    interrupted = cause;
                }
                (stderr, follow) = await errors.ConfigureAwait(false);
                stdout = await output.ConfigureAwait(false);
                ended = await engine.WaitForExitStatusAsync(CancellationToken.None).ConfigureAwait(false);
            }
            catch
            {
                engine.Signal(PosixSignal.SIGTERM);
                await ((Task)errors).ConfigureAwait(ConfigureAwaitOptions.SuppressThrowing);
                await Task.WhenAll(engine.StandardError.BaseStream.CopyToAsync(System.IO.Stream.Null), output, engine.WaitForExitAsync(CancellationToken.None))
                    .ConfigureAwait(ConfigureAwaitOptions.SuppressThrowing);
                throw;
            }

            try
            {
                return JsonSerializer.Deserialize(stdout, OperationJson.Default.Options.GetTypeInfo<OperationResult<TOutput>>()) ?? throw new JsonException();
            }
            catch (Exception source) when (source is JsonException or NotSupportedException)
            {
                OperationException failure = new(operation.Name, ended, stderr, follow, interrupted is null ? source : new AggregateException(interrupted, source));
                if (cancellationToken.IsCancellationRequested) throw new OperationCanceledException(failure.Message, failure, cancellationToken);
                throw failure;
            }
        }

        private static async Task<(string Diagnostics, RunFollowInput? Follow)> ReadProgressAsync(
            StreamReader input, IProgress<Progress>? progress, RunFollowInput? follow, CancellationToken cancellationToken)
        {
            if (progress is null) return (await input.ReadToEndAsync().ConfigureAwait(false), follow);
            StringBuilder diagnostics = new();
            while (await input.ReadLineAsync().ConfigureAwait(false) is string line)
            {
                if (!line.StartsWith(OperationJson.ProgressPrefix, StringComparison.Ordinal))
                {
                    diagnostics.AppendLine(line);
                    continue;
                }
                JsonElement change;
                try
                {
                    change = JsonElement.Parse(line.AsSpan(OperationJson.ProgressPrefix.Length));
                }
                catch (JsonException)
                {
                    continue;
                }
                string? kind = change.GetProperty("kind").GetString();
                if (kind is "run") follow = new() { Id = change.GetProperty("id").GetGuid(), Environment = change.GetProperty("environment").GetString(), After = follow?.After };
                try
                {
                    if (Read(change) is { } known) progress.Report(known);
                    if (kind is "runEvent" && follow is { } run && change.GetProperty("id").GetGuid() == run.Id
                        && change.GetProperty("sequence").GetUInt64() is var sequence && sequence == run.After.GetValueOrDefault() + 1)
                        follow = run with { After = sequence };
                }
                catch (OperationCanceledException) when (cancellationToken.IsCancellationRequested)
                {
                }
            }
            return (diagnostics.ToString(), follow);

            static Progress? Read(JsonElement change)
            {
                try
                {
                    return change.Deserialize(OperationJson.Default.Progress);
                }
                catch (Exception source) when (source is JsonException or NotSupportedException)
                {
                    return null;
                }
            }
        }
    }
}
