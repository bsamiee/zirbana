using System.Collections.Concurrent;
using System.Data.Common;
using System.Diagnostics;
using System.Diagnostics.CodeAnalysis;
using System.Runtime.ExceptionServices;
using System.Security.Cryptography;
using System.Text;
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

    internal static Outcome Diverged { get; } = new("diverged");

    public static Outcome Retry(TimeSpan? delay = null, string? reason = null) => new("retry", delay, reason);

    public static Outcome Failed(string? reason = null) => new("failed", reason: reason);

    internal JsonNode ToJson()
    {
        if (this == Completed || this == Diverged) return _result.Kind;
        JsonObject details = _result.Kind is "retry" ? new() { ["delay"] = _result.Delay } : [];
        if (_result.Reason is { } reason) details["reason"] = reason;
        return new JsonObject { [_result.Kind] = details };
    }
}

public abstract record EffectOutcome<TResult>
{
    private EffectOutcome() { }

    public sealed record Applied(TResult Result, string? Receipt = null) : EffectOutcome<TResult>;

    public sealed record Absent : EffectOutcome<TResult>;

    public sealed record Unknown(string? Receipt = null) : EffectOutcome<TResult>;
}

public sealed class EffectUnknownException(string key, string? receipt = null, Exception? cause = null)
    : Exception($"The outcome of effect {key} is unknown{(receipt is null ? "" : $", receipt {receipt}")}", cause)
{
    public string Key { get; } = key;

    public string? Receipt { get; } = receipt;
}

public sealed class CommitUnknownException(string job, string delivery, Exception? cause = null)
    : Exception($"The transaction of job {job}, delivery {delivery}, may have committed", cause)
{
    public string Job { get; } = job;

    public string Delivery { get; } = delivery;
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

    public string IdempotencyKey(string name) => new Guid(MD5.HashData(Encoding.UTF8.GetBytes($"{Id}/key:{name}")), bigEndian: true).ToString();

    public async Task<TResult> StepAsync<TResult>(string name, Func<Task<TResult>> effect) => Workflow.Read<TResult>(
        await Workflow.RecordAsync(name, async () => Workflow.Serialize(await effect().ConfigureAwait(false))).ConfigureAwait(false));

    public async Task StepAsync(string name, Func<Task> effect) => await Workflow.RecordAsync(name, async () =>
    {
        await effect().ConfigureAwait(false);
        return null;
    }).ConfigureAwait(false);

    public async Task<TResult> StepExternalAsync<TResult>(string name, Func<string, string?, Task<EffectOutcome<TResult>>> lookup, Func<string, Task<EffectOutcome<TResult>>> effect) =>
        Workflow.Read<TResult>(await Workflow.ResolveAsync(name, lookup, effect).ConfigureAwait(false));

    public async Task<TResult> StepInTransactionAsync<TResult>(string name, DbConnection connection, Func<DbTransaction, Task<TResult>> effect) =>
        Workflow.Read<TResult>(await Workflow.StepInTransactionAsync(name, connection, async tx => Workflow.Serialize(await effect(tx).ConfigureAwait(false))).ConfigureAwait(false));

    public async Task StepInTransactionAsync(string name, DbConnection connection, Func<DbTransaction, Task> effect) =>
        await Workflow.StepInTransactionAsync(name, connection, async transaction =>
        {
            await effect(transaction).ConfigureAwait(false);
            return null;
        }).ConfigureAwait(false);

    public Task CompleteInTransactionAsync(DbConnection connection, Func<DbTransaction, Task> effect) => Workflow.CompleteInTransactionAsync(connection, effect);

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
    private readonly TaskCompletionSource _drained = new(TaskCreationOptions.RunContinuationsAsynchronously);
    private readonly Lock _completion = new();
    private readonly CancellationTokenSource _cancellation = new();
    private readonly AsyncLocal<int?> _enclosingStep = new();
    private Task _cancelling = Task.CompletedTask;
    private volatile string? _endReason;
    private volatile Outcome? _transaction;
    private int _running = 1;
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

        Release();
        await _drained.Task.ConfigureAwait(false);
        string? reason = End();
        if (_transaction is { } committed && (committed == Outcome.Completed || committed == Outcome.Diverged)) outcome = committed;
        else if (outcome == Outcome.Completed && (reason is not null || _transaction is not null)) outcome = Outcome.Retry();
        if (reason is not "suspended") Send("complete", WorkerJson.Fields(("id", delivered.Id), ("delivery", delivered.Delivery), ("outcome", outcome.ToJson())));
        await _cancelling.ConfigureAwait(ConfigureAwaitOptions.SuppressThrowing);
        _cancellation.Dispose();
    }

    internal Task<JsonElement> RecordAsync(string name, Func<Task<JsonNode?>> effect) => CallAsync("step", name, async (_, follow) =>
        (await follow(new JsonObject { ["result"] = await effect().ConfigureAwait(false) }).ConfigureAwait(false)).Result);

    internal Task<JsonElement> ResolveAsync<TResult>(string name, Func<string, string?, Task<EffectOutcome<TResult>>> lookup, Func<string, Task<EffectOutcome<TResult>>> effect) =>
        CallAsync("step", name, async (opened, follow) =>
        {
            EffectReservation reserved = opened.Effect ?? throw new EngineException($"No reservation for step {name}");
            string? receipt = reserved.Receipt;
            EffectOutcome<TResult> outcome;
            try
            {
                EffectOutcome<TResult> found = reserved.Unknown ? await lookup(reserved.Key, reserved.Receipt).ConfigureAwait(false) : new EffectOutcome<TResult>.Absent();
                _cancellation.Token.ThrowIfCancellationRequested();
                outcome = found is EffectOutcome<TResult>.Absent ? await effect(reserved.Key).ConfigureAwait(false) : found;
                switch (outcome)
                {
                    case EffectOutcome<TResult>.Applied(var value, var received):
                        receipt = received ?? receipt;
                        JsonObject applied = WorkerJson.Fields(("receipt", received));
                        try
                        {
                            applied["result"] = Serialize(value);
                        }
                        catch when (received is not null && received != reserved.Receipt)
                        {
                            await follow(applied).ConfigureAwait(false);
                            throw;
                        }
                        return (await follow(applied).ConfigureAwait(false)).Result;
                    case EffectOutcome<TResult>.Unknown({ } received) when received != reserved.Receipt:
                        receipt = received;
                        await follow(new JsonObject { ["receipt"] = received }).ConfigureAwait(false);
                        break;
                }
            }
            catch (Exception cause) when (cause is not OperationCanceledException || _endReason is null)
            {
                throw new EffectUnknownException(reserved.Key, receipt, cause);
            }

            if (outcome is EffectOutcome<TResult>.Absent) throw new InvalidOperationException($"The supplier did not apply effect {reserved.Key}");
            throw new EffectUnknownException(reserved.Key, receipt);
        }, external: true);

    internal Task<JsonElement> StepInTransactionAsync(string name, DbConnection connection, Func<DbTransaction, Task<JsonNode?>> effect) =>
        CallAsync("step", name, (opened, follow) => TransactAsync(connection, effect, (opened.Step ?? throw new EngineException($"No transaction identity for step {name}"), opened.Request, follow)));

    internal Task CompleteInTransactionAsync(DbConnection connection, Func<DbTransaction, Task> effect) => TrackAsync(() => TransactAsync(connection, async transaction =>
    {
        await effect(transaction).ConfigureAwait(false);
        return null;
    }), completing: true);

    internal Task<JsonElement> CallAsync(string kind, string name, Func<Answer, Func<JsonObject?, Task<Answer>>, Task<JsonElement>>? effect = null, TimeSpan? delay = null, bool? external = null) =>
        TrackAsync(async () =>
        {
            int request = NextRequest();
            int? within = _enclosingStep.Value;
            Task<Answer> Follow(JsonObject? changes)
            {
                JsonObject call = changes ?? [];
                call["operation"] = WorkerJson.Fields(("kind", kind), ("name", name));
                if (within.HasValue) call["within"] = within.Value;
                if (delay.HasValue) call["delay"] = WorkerJson.Microseconds(delay);
                if (external.HasValue) call["external"] = external.Value;
                return AskAsync("ask", request, call);
            }

            try
            {
                Answer answer = await Follow(null).ConfigureAwait(false);
                if (effect is null || answer.Result.ValueKind is not JsonValueKind.Undefined) return answer.Result;
                _cancellation.Token.ThrowIfCancellationRequested();
                _enclosingStep.Value = request;
                return await effect(answer, Follow).ConfigureAwait(false);
            }
            catch (Exception error)
            {
                if (_endReason is null) Send("failed", WorkerJson.Fields(("delivery", delivered.Delivery), ("request", request), ("reason", Describe(error))));
                throw;
            }
        });

    internal void Receive(Answer answer) => _pending.GetValueOrDefault(answer.Request)?.TrySetResult(answer);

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

    private int NextRequest() => Interlocked.Increment(ref _requestCount);

    private void Release()
    {
        lock (_completion)
            if (--_running == 0) _drained.SetResult();
    }

    private async Task<JsonElement> TrackAsync(Func<Task<JsonElement>> start, bool completing = false)
    {
        lock (_completion)
        {
            if (_running == 0 || _transaction is not null) throw new InvalidOperationException($"Job {delivered.Id} already requested completion");
            if (completing) _transaction = Outcome.Retry();
            if (completing && _running > 1) throw new InvalidOperationException($"Job {delivered.Id} has unfinished steps");
            _running++;
        }
        try
        {
            JsonElement result = await start().ConfigureAwait(false);
            if (completing) _transaction = Outcome.Completed;
            return result;
        }
        finally
        {
            Release();
        }
    }

    private async Task<JsonElement> TransactAsync(DbConnection connection, Func<DbTransaction, Task<JsonNode?>> effect, (string Id, int Request, Func<JsonObject?, Task<Answer>> Follow)? step = null)
    {
        if (step is null) await AskAsync("check", NextRequest(), []).ConfigureAwait(false);
        CancellationToken token = _cancellation.Token;
        bool ready = false;
        Exception? failure = null;
        try
        {
            await using DbTransaction transaction = await connection.BeginTransactionAsync(token).ConfigureAwait(false);
            Task<object?> ExecuteAsync(string sql, params object[] values) => Jobs.SelectAsync<object?>(connection, transaction, sql, values, token);
            await ExecuteAsync("SELECT jobs.open_operation($1::uuid, $2::uuid)", delivered.Id, delivered.Delivery).ConfigureAwait(false);
            token.ThrowIfCancellationRequested();
            JsonNode? result = await effect(transaction).ConfigureAwait(false);
            token.ThrowIfCancellationRequested();
            try
            {
                if (step is { } opened)
                {
                    await AskAsync("check", NextRequest(), WorkerJson.Fields(("within", opened.Request))).ConfigureAwait(false);
                    await ExecuteAsync("SELECT jobs.finish_step($1::uuid, $2::uuid, $3::uuid, $4::jsonb) IS NOT NULL", delivered.Id, delivered.Delivery, opened.Id, result?.ToJsonString() ?? "null").ConfigureAwait(false);
                }
                else
                {
                    object? applied = await ExecuteAsync("SELECT jobs.complete($1::uuid, $2::uuid)", delivered.Id, delivered.Delivery).ConfigureAwait(false);
                    if (applied is not bool completed) throw new EngineException($"No completion result for job {delivered.Id}");
                    if (!completed)
                    {
                        await transaction.RollbackAsync(token).ConfigureAwait(false);
                        return default;
                    }
                }
            }
            catch (DbException error) when (error.SqlState is "JB004")
            {
                _transaction = Outcome.Diverged;
                throw;
            }

            token.ThrowIfCancellationRequested();
            ready = true;
            await transaction.CommitAsync(token).ConfigureAwait(false);
        }
        catch (Exception cause) when (ready && (cause is not OperationCanceledException || _endReason is null))
        {
            failure = cause;
        }

        if (step is null && failure is null) return default;
        try
        {
            Answer answer = await (step is { } recorded ? recorded.Follow(null) : AskAsync("completed", NextRequest(), [])).ConfigureAwait(false);
            if (step is null ? answer.Result.ValueKind is JsonValueKind.True : answer.Result.ValueKind is not JsonValueKind.Undefined) return answer.Result;
        }
        catch (Exception cause) when (failure is not null && (cause is not OperationCanceledException || _endReason is null))
        {
            throw new CommitUnknownException(delivered.Id, delivered.Delivery, new AggregateException(failure, cause));
        }

        if (failure is not null) ExceptionDispatchInfo.Throw(failure);
        throw new CommitUnknownException(delivered.Id, delivered.Delivery);
    }

    private async Task<Answer> AskAsync(string kind, int request, JsonObject call)
    {
        if (_endReason is { } reason) throw new OperationCanceledException($"The attempt is over: {reason}");
        TaskCompletionSource<Answer> received = _pending[request] = new(TaskCreationOptions.RunContinuationsAsynchronously);
        try
        {
            call["delivery"] = delivered.Delivery;
            call["request"] = request;
            Send(kind, call);
            Answer answer = await received.Task.WaitAsync(_cancellation.Token).ConfigureAwait(false);
            _cancellation.Token.ThrowIfCancellationRequested();
            return answer.Reason is { } refusal ? throw new EngineException(refusal) : answer;
        }
        finally
        {
            _pending.TryRemove(request, out _);
        }
    }
}
