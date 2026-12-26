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

    internal sealed class OptionalConverter<T> : JsonConverter<Optional<T>>
    {
        public override Optional<T> Read(ref Utf8JsonReader reader, Type typeToConvert, JsonSerializerOptions options)
            => new(JsonSerializer.Deserialize(ref reader, options.GetTypeInfo<T>())!);

        public override void Write(Utf8JsonWriter writer, Optional<T> value, JsonSerializerOptions options)
            => JsonSerializer.Serialize(writer, value.Value, options.GetTypeInfo<T>());
    }

    internal abstract class AlternativeClassifier<T> : JsonTypeClassifierFactory<T>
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

// --- [OPERATIONS] ----------------------------------------------------------------------

namespace Zirbana
{
    public sealed partial class Engine
    {
        public async Task<OperationResult<TOutput>> InvokeAsync<TInput, TOutput>(
            Operation<TInput, TOutput> operation, TInput input, IProgress<Progress>? progress = null, CancellationToken cancellationToken = default)
        {
            cancellationToken.ThrowIfCancellationRequested();
            ProcessStartInfo command = Command("--progress", progress is null ? "none" : "json", "internal", "operation", operation.Name);
            (command.RedirectStandardInput, command.RedirectStandardOutput, command.RedirectStandardError) = (true, true, true);
            using System.Diagnostics.Process engine = System.Diagnostics.Process.Start(command)!;
            using CancellationTokenRegistration interruption = cancellationToken.Register(() => engine.Signal(PosixSignal.SIGTERM));
            Task<string> output = engine.StandardOutput.ReadToEndAsync();
            Task<string> errors = progress is null ? engine.StandardError.ReadToEndAsync() : ReadProgressAsync(engine.StandardError, progress);
            string stdout;
            string stderr;
            ProcessExitStatus ended;
            try
            {
                await using (System.IO.Stream writer = engine.StandardInput.BaseStream)
                {
                    await JsonSerializer.SerializeAsync(writer, input, OperationJson.Default.Options.GetTypeInfo<TInput>(), cancellationToken).ConfigureAwait(false);
                }
                stderr = await errors.ConfigureAwait(false);
                stdout = await output.ConfigureAwait(false);
                ended = await engine.WaitForExitStatusAsync(CancellationToken.None).ConfigureAwait(false);
            }
            catch
            {
                engine.Signal(PosixSignal.SIGTERM);
                await ((Task)errors).ConfigureAwait(ConfigureAwaitOptions.SuppressThrowing);
                await ((Task)engine.StandardError.ReadToEndAsync()).ConfigureAwait(ConfigureAwaitOptions.SuppressThrowing);
                await ((Task)output).ConfigureAwait(ConfigureAwaitOptions.SuppressThrowing);
                await engine.WaitForExitStatusAsync(CancellationToken.None).ConfigureAwait(false);
                throw;
            }

            cancellationToken.ThrowIfCancellationRequested();
            try
            {
                return JsonSerializer.Deserialize(stdout, OperationJson.Default.Options.GetTypeInfo<OperationResult<TOutput>>()) ?? throw new JsonException();
            }
            catch (JsonException source)
            {
                string reported = string.IsNullOrWhiteSpace(stderr) ? "" : $"\n{stderr.TrimEnd()}";
                throw new EngineException($"Operation {operation.Name} ended with {ended} before returning a result{reported}", source);
            }
        }

        private static async Task<string> ReadProgressAsync(StreamReader input, IProgress<Progress> progress)
        {
            StringBuilder diagnostics = new();
            while (await input.ReadLineAsync().ConfigureAwait(false) is string line)
            {
                if (line.StartsWith(OperationJson.ProgressPrefix, StringComparison.Ordinal))
                    progress.Report(JsonSerializer.Deserialize(line.AsSpan(OperationJson.ProgressPrefix.Length), OperationJson.Default.Progress) ?? throw new JsonException());
                else
                    diagnostics.AppendLine(line);
            }
            return diagnostics.ToString();
        }
    }
}
