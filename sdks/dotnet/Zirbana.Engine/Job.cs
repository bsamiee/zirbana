using System.Collections.Concurrent;
using System.Diagnostics;
using System.Diagnostics.CodeAnalysis;
using System.Text.Json;
using System.Text.Json.Nodes;
using System.Text.Json.Serialization;
using System.Threading.Channels;

namespace Zirbana;

// --- [TYPES] ---------------------------------------------------------------------------

public sealed record Outcome
{
    private readonly (string Kind, string? Delay, string? Reason) _result;

    private Outcome(string kind, TimeSpan? delay = null, string? reason = null) => _result = (kind, WorkerJson.Microseconds(delay), reason);

    public static Outcome Completed { get; } = new("completed");

    public static Outcome Retry(TimeSpan? delay = null, string? reason = null) => new("retry", delay, reason);

    public static Outcome Failed(string? reason = null) => new("failed", reason: reason);

    internal JsonNode ToJson()
    {
        if (this == Completed) return _result.Kind;
        JsonObject details = _result.Kind is "retry" ? new() { ["delay"] = _result.Delay } : [];
        if (_result.Reason is { } reason) details["reason"] = reason;
        return new JsonObject { [_result.Kind] = details };
    }
}

public sealed record Job<TMessage>(string Id, int Attempt, DateTimeOffset Enqueued, IReadOnlyDictionary<string, string> Headers, TMessage Payload, long? Position = null)
{
    [JsonInclude, JsonRequired]
    internal string Delivery { get; init; } = "";

    internal JobAttempt Workflow
    {
        private get => field ?? throw new InvalidOperationException($"No worker delivered job {Id}, so it can neither take a step nor be suspended");
        init;
    }

    public async Task<TResult> StepAsync<TResult>(string name, Func<Task<TResult>> effect) => Workflow.Read<TResult>(
        await Workflow.CallAsync("step", name, async () => Workflow.Serialize(await effect().ConfigureAwait(false))).ConfigureAwait(false));

    public async Task StepAsync(string name, Func<Task> effect) => await Workflow.CallAsync("step", name, async () =>
    {
        await effect().ConfigureAwait(false);
        return null;
    }).ConfigureAwait(false);

    public async Task SleepAsync(TimeSpan duration) => await Workflow.CallAsync("sleep", "sleep", delay: duration).ConfigureAwait(false);

    public async Task<TSignal> WaitAsync<TSignal>(string name, TimeSpan timeout)
    {
        JsonElement answer = await Workflow.CallAsync("wait", name, delay: timeout).ConfigureAwait(false);
        return answer.ValueKind is JsonValueKind.Object ? Workflow.Read<TSignal>(answer.GetProperty("signal")) : throw new TimeoutException($"No signal {name} arrived within {timeout}");
    }

    public override string ToString() => $"{Id} attempt {Attempt}";
}

internal sealed class JobAttempt(Job<JsonElement> delivered, WorkerOptions options, ChannelWriter<JsonNode> requests)
{
    private static readonly ActivitySource s_activities = new("Zirbana");
    private readonly ConcurrentDictionary<int, TaskCompletionSource<Answer>> _pending = new();
    private readonly ConcurrentBag<Task> _calls = [];
    private readonly Lock _completion = new();
    private readonly CancellationTokenSource _cancellation = new();
    private readonly AsyncLocal<int?> _enclosingStep = new();
    private Task _cancelling = Task.CompletedTask;
    private volatile string? _endReason;
    private int _requestCount;

    internal async Task RunAsync<TMessage>(string source, Func<Job<TMessage>, CancellationToken, Task<Outcome>> handler)
    {
        ActivityContext.TryParse(delivered.Headers.GetValueOrDefault("traceparent"), delivered.Headers.GetValueOrDefault("tracestate"), isRemote: true, out ActivityContext sender);
        using Activity? activity = s_activities.StartActivity($"process {source}", ActivityKind.Consumer, sender);
        activity?.SetTag("messaging.operation.name", "process").SetTag("messaging.destination.name", source).SetTag("messaging.message.id", delivered.Id);
        Outcome outcome;
        try
        {
            Job<TMessage> job = new(delivered.Id, delivered.Attempt, delivered.Enqueued, delivered.Headers, Read<TMessage>(delivered.Payload), delivered.Position) { Delivery = delivered.Delivery, Workflow = this };
            outcome = await handler(job, _cancellation.Token).ConfigureAwait(false);
        }
        catch (OperationCanceledException) when (_endReason is not null)
        {
            outcome = Outcome.Retry();
        }
        catch (Exception error)
        {
            outcome = Outcome.Retry(reason: Describe(error));
            activity?.AddException(error).SetStatus(ActivityStatusCode.Error);
            try
            {
                options.Failed(delivered, error);
            }
            catch (Exception unreported)
            {
                requests.TryComplete(new AggregateException($"Job {delivered} failed, and so did the report of it", error, unreported));
            }
        }

        await Task.WhenAll(_calls).ConfigureAwait(ConfigureAwaitOptions.SuppressThrowing);
        string? reason = End();
        if (reason is not null && outcome == Outcome.Completed) outcome = Outcome.Retry();
        if (reason is not "suspended") Send("complete", WorkerJson.Fields(("id", delivered.Id), ("delivery", delivered.Delivery), ("outcome", outcome.ToJson())));
        await _cancelling.ConfigureAwait(ConfigureAwaitOptions.SuppressThrowing);
        _cancellation.Dispose();
    }

    internal Task<JsonElement> CallAsync(string kind, string name, Func<Task<JsonNode?>>? effect = null, TimeSpan? delay = null)
    {
        int request = Interlocked.Increment(ref _requestCount);
        Task<JsonElement> call = PerformAsync(request, effect, WorkerJson.Fields(
            ("delivery", delivered.Delivery),
            ("request", request),
            ("within", _enclosingStep.Value),
            ("operation", WorkerJson.Fields(("kind", kind), ("name", name))),
            ("delay", WorkerJson.Microseconds(delay))));
        _calls.Add(call);
        return call;
    }

    internal void Receive(Answer answer)
    {
        if (_pending.TryRemove(answer.Request, out TaskCompletionSource<Answer>? reply)) reply.TrySetResult(answer);
    }

    internal string? End(string? reason = null)
    {
        lock (_completion)
        {
            if (_endReason is { } previous) return previous;
            _endReason = reason ?? "its handler has returned";
            if (reason is not null) _cancelling = _cancellation.CancelAsync();
            return null;
        }
    }

    [UnconditionalSuppressMessage("Trimming", "IL2026", Justification = "A trimmed app reads types from the resolver of its options alone, and any other type is refused by name")]
    [UnconditionalSuppressMessage("AOT", "IL3050", Justification = "An app compiled ahead of time reads types from the resolver of its options alone, and any other type is refused by name")]
    internal TValue Read<TValue>(JsonElement value) => typeof(TValue) == typeof(JsonElement) ? (TValue)(object)value : value.Deserialize<TValue>(options.Json)!;

    [UnconditionalSuppressMessage("Trimming", "IL2026", Justification = "A trimmed app reads types from the resolver of its options alone, and any other type is refused by name")]
    [UnconditionalSuppressMessage("AOT", "IL3050", Justification = "An app compiled ahead of time reads types from the resolver of its options alone, and any other type is refused by name")]
    internal JsonNode? Serialize<TValue>(TValue value) => JsonSerializer.SerializeToNode(value, options.Json);

    private static string Describe(Exception error) => $"{error.GetType()}: {error.Message}";

    private void Send(string kind, JsonNode message) => requests.TryWrite(new JsonObject { [kind] = message });

    private async Task<JsonElement> PerformAsync(int request, Func<Task<JsonNode?>>? effect, JsonObject call)
    {
        try
        {
            JsonElement recorded = await AskAsync(request, effect is null ? call : call.DeepClone()).ConfigureAwait(false);
            if (effect is null || recorded.ValueKind is not JsonValueKind.Undefined) return recorded;
            _enclosingStep.Value = request;
            call["result"] = await effect().ConfigureAwait(false);
            return await AskAsync(request, call).ConfigureAwait(false);
        }
        catch (Exception error)
        {
            if (_endReason is null) Send("failed", WorkerJson.Fields(("delivery", delivered.Delivery), ("request", request), ("reason", Describe(error))));
            throw;
        }
    }

    private async Task<JsonElement> AskAsync(int request, JsonNode call)
    {
        if (_endReason is { } reason) throw new OperationCanceledException($"The attempt is over: {reason}");
        TaskCompletionSource<Answer> received = _pending[request] = new(TaskCreationOptions.RunContinuationsAsynchronously);
        Send("ask", call);
        Answer answer = await received.Task.WaitAsync(_cancellation.Token).ConfigureAwait(false);
        return answer.Reason is { } refusal ? throw new EngineException(refusal) : answer.Result;
    }
}
