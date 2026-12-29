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

// --- [OUTCOMES]

public sealed record Outcome
{
    private enum Settlement { Completed, Diverged, Failed, Retry }

    private readonly (Settlement State, TimeSpan? Delay, string? Reason) _result;

    private Outcome(Settlement state, TimeSpan? delay = null, string? reason = null) => _result = (state, delay, reason);

    public static Outcome Completed { get; } = new(Settlement.Completed);

    internal static Outcome Diverged { get; } = new(Settlement.Diverged);

    public static Outcome Retry(TimeSpan? delay = null, string? reason = null) => new(Settlement.Retry, delay, reason);

    public static Outcome Failed(string? reason = null) => new(Settlement.Failed, reason: reason);

    internal JsonNode Settle(Outcome? transaction, bool interrupted)
    {
        Outcome settled = transaction switch
        {
            { _result.State: Settlement.Completed or Settlement.Diverged } committed => committed,
            _ when _result.State is Settlement.Completed && (interrupted || transaction is not null) => Retry(),
            _ => this,
        };
        (Settlement state, TimeSpan? delay, string? reason) = settled._result;
        switch (state)
        {
            case Settlement.Completed: return "completed";
            case Settlement.Diverged: return "diverged";
            case Settlement.Failed: return new JsonObject { ["failed"] = WorkerJson.Fields(("reason", reason)) };
            default:
                JsonObject details = WorkerJson.Fields(("reason", reason));
                details["delay"] = WorkerJson.Microseconds(delay);
                return new JsonObject { ["retry"] = details };
        }
    }
}

public closed record EffectOutcome<TResult>
{
    public sealed record Applied(TResult Result, string? Receipt = null) : EffectOutcome<TResult>;

    public sealed record Absent : EffectOutcome<TResult>;

    public sealed record Unknown(string? Receipt = null) : EffectOutcome<TResult>;
}

// --- [RECOVERY]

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

// --- [DELIVERY]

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

    public Task<TResult> StepAsync<TResult>(string name, Func<Task<TResult>> effect) =>
        Workflow.RecordAsync<TResult>(name, async () => Workflow.Serialize(await effect().ConfigureAwait(false)));

    public Task StepAsync(string name, Func<Task> effect) => Workflow.RecordAsync<JsonElement>(name, async () =>
    {
        await effect().ConfigureAwait(false);
        return null;
    });

    public Task<TResult> StepExternalAsync<TResult>(string name, Func<string, string?, Task<EffectOutcome<TResult>>> lookup, Func<string, Task<EffectOutcome<TResult>>> effect) =>
        Workflow.ResolveAsync(name, lookup, effect);

    public Task<TResult> StepInTransactionAsync<TResult>(string name, DbConnection connection, Func<DbTransaction, Task<TResult>> effect) =>
        Workflow.StepInTransactionAsync<TResult>(name, connection, async tx => Workflow.Serialize(await effect(tx).ConfigureAwait(false)));

    public Task StepInTransactionAsync(string name, DbConnection connection, Func<DbTransaction, Task> effect) =>
        Workflow.StepInTransactionAsync<JsonElement>(name, connection, async transaction =>
        {
            await effect(transaction).ConfigureAwait(false);
            return null;
        });

    public Task CompleteInTransactionAsync(DbConnection connection, Func<DbTransaction, Task> effect) => Workflow.CompleteInTransactionAsync(connection, effect);

    public Task SleepAsync(TimeSpan duration) => Workflow.CallAsync("sleep", "sleep",
        static value => value.ValueKind is JsonValueKind.True ? value : throw new JsonException(), delay: duration);

    public async Task<TSignal> WaitAsync<TSignal>(string name, TimeSpan timeout)
    {
        (bool received, TSignal? signal) = await Workflow.CallAsync<(bool, TSignal?)>("wait", name,
            answer => answer.ValueKind switch
            {
                JsonValueKind.Object when answer.TryGetProperty("signal", out JsonElement payload) => (true, Workflow.Read<TSignal>(payload)),
                JsonValueKind.String when answer.ValueEquals("timeout") => default,
                _ => throw new JsonException(),
            },
            delay: timeout).ConfigureAwait(false);
        return received ? signal! : throw new TimeoutException($"No signal {name} arrived within {timeout}");
    }

    public override string ToString() => $"{Id} attempt {Attempt}";
}

internal sealed class JobAttempt(Job<JsonElement> delivered, WorkerOptions options, ChannelWriter<JsonNode> requests, CancellationToken stopping)
{
    private static readonly ActivitySource s_activities = new("Zirbana");
    private readonly ConcurrentDictionary<int, TaskCompletionSource<Answer>> _pending = new();
    private readonly TaskCompletionSource _drained = new(TaskCreationOptions.RunContinuationsAsynchronously);
    private readonly Lock _completion = new();
    private readonly CancellationTokenSource _cancellation = new();
    private readonly AsyncLocal<int?> _enclosingStep = new();
    private Task _cancelling = Task.CompletedTask;
    private CancellationReason? _cancelled;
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
        catch (OperationCanceledException cancellation) when (_cancellation.IsCancellationRequested || stopping.IsCancellationRequested && cancellation.CancellationToken == stopping)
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
        if (_cancelled is not CancellationReason.Suspended)
            Send("complete", WorkerJson.Fields(("id", delivered.Id), ("delivery", delivered.Delivery), ("outcome", outcome.Settle(_transaction, _cancelled.HasValue))));
        await _cancelling.ConfigureAwait(ConfigureAwaitOptions.SuppressThrowing);
        _cancellation.Dispose();
    }

    internal Task<TResult> RecordAsync<TResult>(string name, Func<Task<JsonNode?>> effect) => CallAsync("step", name, Read<TResult>, async (_, follow) =>
        (await follow(new JsonObject { ["result"] = await effect().ConfigureAwait(false) }).ConfigureAwait(false)).Result);

    internal Task<TResult> ResolveAsync<TResult>(string name, Func<string, string?, Task<EffectOutcome<TResult>>> lookup, Func<string, Task<EffectOutcome<TResult>>> effect) =>
        CallAsync("step", name, Read<TResult>, async (opened, follow) =>
        {
            EffectReservation reserved = opened.Effect ?? throw new EngineException($"No reservation for step {name}");
            string? receipt = reserved.Receipt;
            Exception? encoding = null;
            try
            {
                EffectOutcome<TResult> found = reserved.Unknown ? await lookup(reserved.Key, receipt).ConfigureAwait(false) : new EffectOutcome<TResult>.Absent();
                if (found is EffectOutcome<TResult>.Absent)
                {
                    _cancellation.Token.ThrowIfCancellationRequested();
                    stopping.ThrowIfCancellationRequested();
                    found = await effect(reserved.Key).ConfigureAwait(false);
                }
                JsonObject? report = null;
                switch (found)
                {
                    case EffectOutcome<TResult>.Applied(var value, var confirmed):
                        receipt = confirmed ?? receipt;
                        report = WorkerJson.Fields(("receipt", receipt));
                        try
                        {
                            report["result"] = Serialize(value);
                        }
                        catch (Exception cause) when (receipt != reserved.Receipt)
                        {
                            encoding = cause;
                        }
                        break;
                    case EffectOutcome<TResult>.Unknown({ } pending) when pending != receipt:
                        receipt = pending;
                        report = new() { ["receipt"] = receipt };
                        break;
                    case EffectOutcome<TResult>.Absent:
                        throw new InvalidOperationException($"The supplier did not apply effect {reserved.Key}");
                }
                if (report is not null && (await follow(report).ConfigureAwait(false)).Result is { ValueKind: not JsonValueKind.Undefined } result)
                    return result;
            }
            catch (Exception cause)
            {
                throw new EffectUnknownException(reserved.Key, receipt, encoding is null ? cause : new AggregateException(encoding, cause));
            }
            throw new EffectUnknownException(reserved.Key, receipt, encoding);
        }, external: true);

    internal Task<TResult> StepInTransactionAsync<TResult>(string name, DbConnection connection, Func<DbTransaction, Task<JsonNode?>> effect) =>
        CallAsync("step", name, Read<TResult>, (opened, follow) => TransactAsync(connection, effect, (opened.Step ?? throw new EngineException($"No transaction identity for step {name}"), opened.Request, follow)));

    internal Task CompleteInTransactionAsync(DbConnection connection, Func<DbTransaction, Task> effect) => TrackAsync(() => TransactAsync(connection, async transaction =>
    {
        await effect(transaction).ConfigureAwait(false);
        return null;
    }), completing: true);

    internal Task<TResult> CallAsync<TResult>(
        string kind, string name, Func<JsonElement, TResult> read,
        Func<Answer, Func<JsonObject?, Task<Answer>>, Task<JsonElement>>? effect = null, TimeSpan? delay = null, bool? external = null) =>
        TrackAsync(async () =>
        {
            int request = NextRequest();
            int? within = _enclosingStep.Value;
            async Task<Answer> Follow(JsonObject? changes)
            {
                JsonObject call = changes ?? [];
                call["operation"] = WorkerJson.Fields(("kind", kind), ("name", name));
                if (within.HasValue) call["within"] = within.Value;
                if (delay.HasValue) call["delay"] = WorkerJson.Microseconds(delay);
                if (external.HasValue) call["external"] = external.Value;
                Answer answer = await AskAsync("ask", request, call).ConfigureAwait(false);
                return answer switch
                {
                    { Step: null, Effect: null, Result.ValueKind: not JsonValueKind.Undefined } => answer,
                    { Step: not null, Result.ValueKind: JsonValueKind.Undefined } when effect is not null => answer,
                    _ => throw new JsonException($"Invalid reply for {kind} {name}"),
                };
            }

            JsonElement result = default;
            try
            {
                Answer answer = await Follow(null).ConfigureAwait(false);
                result = answer.Result;
                if (answer.Step is not null && effect is not null)
                {
                    _cancellation.Token.ThrowIfCancellationRequested();
                    _enclosingStep.Value = request;
                    result = await effect(answer, Follow).ConfigureAwait(false);
                    if (result.ValueKind is JsonValueKind.Undefined) throw new EngineException($"No recorded result for {kind} {name}");
                }
                TResult decoded = read(result);
                Send("decoded", WorkerJson.Fields(("delivery", delivered.Delivery), ("request", request)));
                return decoded;
            }
            catch (Exception error) when (result.ValueKind is not JsonValueKind.Undefined || !_cancellation.IsCancellationRequested)
            {
                Send("failed", WorkerJson.Fields(("delivery", delivered.Delivery), ("request", request), ("reason", Describe(error))));
                throw;
            }
        });

    internal TaskCompletionSource<Answer>? Pending(int request) => _pending.GetValueOrDefault(request);

    internal void Cancel(CancellationReason reason)
    {
        lock (_completion)
        {
            if (_running == 0 || _cancelled.HasValue) return;
            _cancelled = reason;
            _cancelling = _cancellation.CancelAsync();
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

    private async Task<TResult> TrackAsync<TResult>(Func<Task<TResult>> start, bool completing = false)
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
            TResult result = await start().ConfigureAwait(false);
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
        catch (Exception cause) when (ready)
        {
            failure = cause;
        }

        if (step is null && failure is null) return default;
        try
        {
            Answer answer = await (step is { } recorded ? recorded.Follow(null) : AskAsync("completed", NextRequest(), [])).ConfigureAwait(false);
            if (step is null ? answer.Result.ValueKind is JsonValueKind.True : answer.Result.ValueKind is not JsonValueKind.Undefined) return answer.Result;
        }
        catch (Exception cause) when (failure is not null)
        {
            throw new CommitUnknownException(delivered.Id, delivered.Delivery, new AggregateException(failure, cause));
        }

        if (failure is not null) ExceptionDispatchInfo.Throw(failure);
        throw new CommitUnknownException(delivered.Id, delivered.Delivery);
    }

    private async Task<Answer> AskAsync(string kind, int request, JsonObject call)
    {
        CancellationToken token = _cancellation.Token;
        token.ThrowIfCancellationRequested();
        TaskCompletionSource<Answer> received = _pending[request] = new(TaskCreationOptions.RunContinuationsAsynchronously);
        try
        {
            call["delivery"] = delivered.Delivery;
            call["request"] = request;
            Send(kind, call);
            await using CancellationTokenRegistration cancellation = token.Register(() => received.TrySetCanceled(token));
            return await received.Task.ConfigureAwait(false);
        }
        finally
        {
            _pending.TryRemove(request, out _);
        }
    }
}
