using System.Collections.Concurrent;
using System.Data.Common;
using System.Diagnostics;
using System.Runtime.ExceptionServices;
using System.Security.Cryptography;
using System.Text;
using System.Text.Json;
using System.Threading.Channels;

namespace Zirbana;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [OUTCOMES]

public closed record Outcome
{
    private sealed record Completion : Outcome;

    private sealed record Rejection(string? Reason) : Outcome;

    private sealed record Postponement(TimeSpan? Delay, string? Reason) : Outcome;

    public static Outcome Completed { get; } = new Completion();

    public static Outcome Retry(TimeSpan? delay = null, string? reason = null) => new Postponement(delay, reason);

    public static Outcome Failed(string? reason = null) => new Rejection(reason);

    internal Settlement Settle() => this switch
    {
        Completion => SettlementWord.Completed,
        Rejection(var reason) => new FailedSettlement(new(reason)),
        Postponement(var delay, var reason) => new RetrySettlement(new(delay, reason)),
    };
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
    internal JobAttempt Workflow
    {
        private get => field ?? throw new InvalidOperationException($"No worker delivered job {Id}, so it can neither take a step nor be suspended");
        init;
    }

    public string IdempotencyKey(string name) => new Guid(MD5.HashData(Encoding.UTF8.GetBytes($"{Id}/key:{name}")), bigEndian: true).ToString();

    public Task<TResult> StepAsync<TResult>(string name, Func<Task<TResult>> effect) => Workflow.StepAsync(name, effect);

    public Task StepAsync(string name, Func<Task> effect) => Workflow.StepAsync(name, async () =>
    {
        await effect().ConfigureAwait(false);
        return Payloads.Null;
    });

    public Task<TResult> StepExternalAsync<TResult>(string name, Func<string, string?, Task<EffectOutcome<TResult>>> lookup, Func<string, Task<EffectOutcome<TResult>>> effect) =>
        Workflow.StepExternalAsync(name, lookup, effect);

    public Task<TResult> StepInTransactionAsync<TResult>(string name, DbConnection connection, Func<DbTransaction, Task<TResult>> effect) =>
        Workflow.StepInTransactionAsync(name, connection, effect);

    public Task StepInTransactionAsync(string name, DbConnection connection, Func<DbTransaction, Task> effect) => Workflow.StepInTransactionAsync(name, connection, async transaction =>
    {
        await effect(transaction).ConfigureAwait(false);
        return Payloads.Null;
    });

    public Task CompleteInTransactionAsync(DbConnection connection, Func<DbTransaction, Task> effect) => Workflow.CompleteInTransactionAsync(connection, effect);

    public Task SleepAsync(TimeSpan duration) => Workflow.SuspendAsync(new SleepOperation(new(duration)), static over => over);

    public async Task<TSignal> WaitAsync<TSignal>(string name, TimeSpan timeout) =>
        await Workflow.SuspendAsync(new WaitOperation(new(name, timeout)), Workflow.ReadSignal<TSignal>).ConfigureAwait(false) is { Payload: var signal }
            ? signal
            : throw new TimeoutException($"No signal {name} arrived within {timeout}");

    public override string ToString() => $"{Id} attempt {Attempt}";
}

internal sealed record SignalAnswer<TPayload>(TPayload Payload);

internal sealed class JobAttempt(Delivery delivered, Payloads payloads, ChannelWriter<WorkerRequest> requests)
{
    private static readonly ActivitySource s_activities = new("Zirbana");
    private readonly ConcurrentDictionary<int, TaskCompletionSource<Answer>> _pending = new();
    private readonly TaskCompletionSource _idle = new(TaskCreationOptions.RunContinuationsAsynchronously);
    private readonly CancellationTokenSource _cancellation = new();
    private readonly CancellationTokenSource _lease = new();
    private readonly AsyncLocal<int?> _enclosingStep = new();
    private readonly CountdownEvent _calls = new(1);
    private int _requestCount;

    // --- [DELIVERY]

    internal async Task RunAsync<TMessage>(string source, Func<Job<TMessage>, CancellationToken, Task<Outcome>> handler, Action<Job<JsonElement>, Exception> failed, CancellationToken stopping)
    {
        ActivityContext.TryParse(delivered.Headers.GetValueOrDefault("traceparent"), delivered.Headers.GetValueOrDefault("tracestate"), isRemote: true, out ActivityContext sender);
        using Activity? activity = s_activities.StartActivity($"process {source}", ActivityKind.Consumer, sender);
        activity?.SetTag("messaging.operation.name", "process").SetTag("messaging.destination.name", source).SetTag("messaging.message.id", delivered.Id);
        Outcome outcome = await HandleAsync().ConfigureAwait(false);
        Release();
        await _idle.Task.ConfigureAwait(false);
        Send(new CompleteRequest(new(delivered.Token, outcome.Settle())));
        _cancellation.Dispose();
        _lease.Dispose();

        async Task<Outcome> HandleAsync()
        {
            try
            {
                return await handler(delivered.Open(payloads.Read<TMessage>(delivered.Payload), this), _cancellation.Token).ConfigureAwait(false);
            }
            catch (OperationCanceledException cancellation) when (_cancellation.IsCancellationRequested || stopping.IsCancellationRequested && cancellation.CancellationToken == stopping)
            {
                return Outcome.Retry();
            }
            catch (Exception error)
            {
                activity?.AddException(error).SetStatus(ActivityStatusCode.Error);
                Report(error);
                return Outcome.Retry(reason: Describe(error));
            }
        }

        void Report(Exception error)
        {
            Job<JsonElement> job = delivered.Open(delivered.Payload, this);
            try
            {
                failed(job, error);
            }
            catch (Exception unreported)
            {
                requests.TryComplete(new AggregateException($"Job {job} failed, and so did the report of it", error, unreported));
            }
        }
    }

    internal void Cancel() => _ = CancelAsync(_cancellation);

    internal void Revoke() => _ = CancelAsync(_cancellation, _lease);

    private async Task CancelAsync(params CancellationTokenSource[] sources)
    {
        if (!_calls.TryAddCount()) return;
        await Task.WhenAll(sources.Select(static source => source.CancelAsync())).ConfigureAwait(ConfigureAwaitOptions.SuppressThrowing);
        Release();
    }

    internal TaskCompletionSource<Answer>? Pending(int request) => _pending.GetValueOrDefault(request);

    // --- [STEPS]

    internal Task<TResult> StepAsync<TResult>(string name, Func<Task<TResult>> effect) => PerformAsync<TResult>(new StepOperation(new(name)), async (request, _) =>
        await AskAsync(request, new RecordAction(new(payloads.Write(await effect().ConfigureAwait(false))))).ConfigureAwait(false));

    internal Task<TResult> StepExternalAsync<TResult>(string name, Func<string, string?, Task<EffectOutcome<TResult>>> lookup, Func<string, Task<EffectOutcome<TResult>>> effect) =>
        PerformAsync<TResult>(new EffectOperation(new(name)), async (request, reserved) =>
        {
            (string key, bool isUnknown, string? saved) = reserved;
            EffectOutcome<TResult> outcome = isUnknown ? await CertainAsync(() => lookup(key, saved), key, saved).ConfigureAwait(false) : new EffectOutcome<TResult>.Absent();
            if (outcome is EffectOutcome<TResult>.Absent)
            {
                await AskAsync(request, ActionWord.Prepare).ConfigureAwait(false);
                outcome = await CertainAsync(() => effect(key), key, saved).ConfigureAwait(false);
            }

            ((JsonElement? result, Exception? fault), string? receipt) = outcome switch
            {
                EffectOutcome<TResult>.Applied applied => (Encode(applied.Result), applied.Receipt),
                EffectOutcome<TResult>.Unknown uncertain => ((null, null), uncertain.Receipt),
                EffectOutcome<TResult>.Absent => throw new InvalidOperationException($"The supplier did not apply effect {key}"),
            };
            Answer answer = await CertainAsync(() => AskAsync(request, new RecordAction(new(result, receipt))), key, receipt ?? saved, fault).ConfigureAwait(false);
            return answer is OpenedAnswer { Opened.Receipt: var latest } ? throw new EffectUnknownException(key, latest, fault) : answer;
        });

    private static async Task<T> CertainAsync<T>(Func<Task<T>> ask, string key, string? receipt, Exception? fault = null)
    {
        try
        {
            return await ask().ConfigureAwait(false);
        }
        catch (Exception cause)
        {
            throw new EffectUnknownException(key, receipt, fault ?? cause);
        }
    }

    private (JsonElement? Result, Exception? Fault) Encode<TResult>(TResult result)
    {
        try
        {
            return (payloads.Write(result), null);
        }
        catch (Exception fault)
        {
            return (null, fault);
        }
    }

    // --- [SUSPENSION]

    internal Task<TResult> SuspendAsync<TResult>(WorkflowOperation operation, Func<JsonElement, TResult> read) =>
        CallAsync(async request => read(Recorded(await OpenAsync(request, operation).ConfigureAwait(false))));

    internal SignalAnswer<TSignal>? ReadSignal<TSignal>(JsonElement answer) =>
        answer.ValueKind is JsonValueKind.Object ? new(payloads.Read<TSignal>(answer.GetProperty("signal"))) : null;

    // --- [TRANSACTIONS]

    internal Task<TResult> StepInTransactionAsync<TResult>(string name, DbConnection connection, Func<DbTransaction, Task<TResult>> effect) =>
        PerformAsync<TResult>(new StepOperation(new(name)), async (request, reserved) => await ConfirmAsync(request, await TransactAsync(connection, async (transaction, execute) =>
        {
            JsonElement result = payloads.Write(await effect(transaction).ConfigureAwait(false));
            await AskAsync(request, ActionWord.Prepare).ConfigureAwait(false);
            await execute("SELECT jobs.finish_step($1::uuid, $2::uuid, $3::uuid, $4::jsonb) IS NOT NULL", [reserved.Key, result.GetRawText()]).ConfigureAwait(false);
        }).ConfigureAwait(false)).ConfigureAwait(false));

    internal Task CompleteInTransactionAsync(DbConnection connection, Func<DbTransaction, Task> effect) => CallAsync(async request =>
    {
        await OpenAsync(request, OperationWord.Completion).ConfigureAwait(false);
        Exception? lost = await TransactAsync(connection, async (transaction, execute) =>
        {
            await effect(transaction).ConfigureAwait(false);
            if (await execute("SELECT jobs.complete($1::uuid, $2::uuid)", []).ConfigureAwait(false) is not true)
                throw new EngineException($"An earlier transaction already completed job {delivered.Id}");
        }).ConfigureAwait(false);
        if (lost is not null) await ConfirmAsync(request, lost).ConfigureAwait(false);
        return Payloads.Null;
    });

    private async Task<Exception?> TransactAsync(DbConnection connection, Func<DbTransaction, Func<string, string[], Task<object?>>, Task> update)
    {
        CancellationToken token = _lease.Token;
        await using DbTransaction transaction = await connection.BeginTransactionAsync(token).ConfigureAwait(false);
        await ExecuteAsync("SELECT jobs.open_operation($1::uuid, $2::uuid)", []).ConfigureAwait(false);
        token.ThrowIfCancellationRequested();
        await update(transaction, ExecuteAsync).ConfigureAwait(false);
        token.ThrowIfCancellationRequested();
        try
        {
            await transaction.CommitAsync(token).ConfigureAwait(false);
            return null;
        }
        catch (Exception lost) when ((State(lost) ?? "08")[..2] is "08" or "57" or "58" or "XX")
        {
            return lost;
        }

        Task<object?> ExecuteAsync(string sql, string[] values) => ScalarQuery.SelectAsync<object?>(connection, transaction, sql, [delivered.Id, delivered.Token, .. values], token);
    }

    private async Task<Answer> ConfirmAsync(int request, Exception? lost)
    {
        Answer answer;
        try
        {
            answer = await AskAsync(request, ActionWord.Read).ConfigureAwait(false);
        }
        catch (Exception cause) when (lost is not null)
        {
            throw new CommitUnknownException(delivered.Id, delivered.Token, new AggregateException(lost, cause));
        }

        if (answer is RecordedAnswer) return answer;
        if (lost is not null) ExceptionDispatchInfo.Throw(lost);
        throw new CommitUnknownException(delivered.Id, delivered.Token);
    }

    // --- [CALLS]

    private Task<TResult> PerformAsync<TResult>(WorkflowOperation operation, Func<int, Reservation, Task<Answer>> effect) => CallAsync(async request =>
    {
        Answer answer = await OpenAsync(request, operation).ConfigureAwait(false);
        if (answer is OpenedAnswer { Opened: var reserved })
        {
            _enclosingStep.Value = request;
            answer = await effect(request, reserved).ConfigureAwait(false);
        }

        return payloads.Read<TResult>(Recorded(answer));
    });

    private async Task<TResult> CallAsync<TResult>(Func<int, Task<TResult>> run)
    {
        if (!_calls.TryAddCount()) throw new InvalidOperationException($"Job {delivered.Id} already ended");
        int request = Interlocked.Increment(ref _requestCount);
        try
        {
            TResult result = await run(request).ConfigureAwait(false);
            Send(new EndRequest(new(delivered.Token, request)));
            return result;
        }
        catch (Exception error)
        {
            Send(new EndRequest(new(delivered.Token, request, new(Describe(error), State(error)))));
            throw;
        }
        finally
        {
            Release();
        }
    }

    private Task<Answer> OpenAsync(int request, WorkflowOperation operation) => AskAsync(request, new OpenAction(new(operation, _enclosingStep.Value)));

    private async Task<Answer> AskAsync(int request, CallAction action)
    {
        CancellationToken token = _lease.Token;
        token.ThrowIfCancellationRequested();
        TaskCompletionSource<Answer> received = _pending[request] = new(TaskCreationOptions.RunContinuationsAsynchronously);
        try
        {
            Send(new CallRequest(new(delivered.Token, request, action)));
            await using CancellationTokenRegistration cancellation = token.Register(() => received.TrySetCanceled(token));
            return await received.Task.ConfigureAwait(false);
        }
        finally
        {
            _pending.TryRemove(request, out _);
        }
    }

    private void Send(WorkerRequest request)
    {
        if (!_lease.IsCancellationRequested) requests.TryWrite(request);
    }

    private void Release()
    {
        if (_calls.Signal()) _idle.SetResult();
    }

    private static JsonElement Recorded(Answer answer) => answer is RecordedAnswer { Recorded: var recorded } ? recorded : throw new JsonException("The engine recorded no result for this call");

    private static string? State(Exception? error) => error switch
    {
        null => null,
        DbException { SqlState: { } state } => state,
        AggregateException group => group.InnerExceptions.Select(State).FirstOrDefault(static state => state is not null),
        _ => State(error.InnerException),
    };

    private static string Describe(Exception error) => $"{error.GetType()}: {error.Message}";
}
