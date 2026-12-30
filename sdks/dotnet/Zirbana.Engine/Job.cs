using System.Data.Common;
using System.Diagnostics;
using System.Globalization;
using System.Runtime.ExceptionServices;
using System.Security.Cryptography;
using System.Text;
using System.Text.Json;
using System.Threading.Channels;

namespace Zirbana;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [COMMANDS]

public abstract record JobCommand
{
    private protected JobCommand()
    {
    }

    public static JobCommand Sleep(TimeSpan duration) => new SleepCommand(duration);

    public static SignalWait<TSignal> Wait<TSignal>(string name, TimeSpan timeout) => new(name, timeout);

    internal abstract Task<Outcome?> ExecuteAsync(JobAttempt attempt);
}

internal sealed record SleepCommand(TimeSpan Duration) : JobCommand
{
    internal override async Task<Outcome?> ExecuteAsync(JobAttempt attempt)
    {
        await attempt.SuspendAsync(new Protocol.OperationSleep { Sleep = new() { Duration = Duration } }, static over => over).ConfigureAwait(false);
        return null;
    }
}

public sealed record SignalWait<TSignal> : JobCommand
{
    internal SignalWait(string name, TimeSpan timeout) => (Name, Timeout) = (name, timeout);

    public string Name { get; }

    public TimeSpan Timeout { get; }

    public SignalResult<TSignal> Result
    {
        get => field ?? throw new InvalidOperationException($"A handler yields its wait for `{Name}` before it reads the result");
        private set;
    }

    public override string ToString() => $"wait for {Name} within {Timeout}";

    internal override async Task<Outcome?> ExecuteAsync(JobAttempt attempt)
    {
        Result = await attempt.SuspendAsync(new Protocol.OperationWait { Wait = new() { Name = Name, Timeout = Timeout } }, attempt.ReadSignal<TSignal>).ConfigureAwait(false);
        return null;
    }
}

public closed record SignalResult<TSignal>
{
    public sealed record Signal(TSignal Payload) : SignalResult<TSignal>;

    public sealed record Timeout : SignalResult<TSignal>;
}

// --- [OUTCOMES]

public closed record Outcome : JobCommand
{
    private sealed record Completion : Outcome;

    private sealed record Rejection(string? Reason) : Outcome;

    private sealed record Postponement(TimeSpan? Delay, string? Reason) : Outcome;

    public static Outcome Completed { get; } = new Completion();

    public static Outcome Retry(TimeSpan? delay = null, string? reason = null) => new Postponement(delay, reason);

    public static Outcome Failed(string? reason = null) => new Rejection(reason);

    internal override Task<Outcome?> ExecuteAsync(JobAttempt attempt) => Task.FromResult<Outcome?>(this);

    internal Protocol.Outcome Settle() => this switch
    {
        Completion => Protocol.OutcomeName.Completed,
        Rejection(var reason) => new Protocol.OutcomeFailed { Failed = new() { Reason = reason } },
        Postponement(var delay, var reason) => new Protocol.OutcomeRetry { Retry = new() { Delay = delay, Reason = reason } },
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

public sealed record Job<TMessage>(
    string Id, int Attempt, DateTimeOffset Enqueued, IReadOnlyDictionary<string, string> Headers, TMessage Payload, long? Position = null, DateTimeOffset? Deadline = null)
{
    internal JobAttempt? Delivery { private get; init; }

    private JobAttempt Workflow => Delivery ?? throw new InvalidOperationException($"No worker delivered job {Id}, so it can neither take a step nor be suspended");

    public CancellationReason? Cancellation => Delivery?.Cancellation;

    public string IdempotencyKey(string name) => new Guid(MD5.HashData(Encoding.UTF8.GetBytes($"{Id}/key:{name}")), bigEndian: true).ToString();

    public Task<TResult> StepAsync<TResult>(string name, Func<Task<TResult>> effect) => Workflow.StepAsync(name, effect);

    public Task StepAsync(string name, Func<Task> effect) => Workflow.StepAsync(name, async () =>
    {
        await effect().ConfigureAwait(false);
        return JobAttempt.Nothing;
    });

    public Task<TResult> StepExternalAsync<TResult>(string name, Func<string, string?, Task<EffectOutcome<TResult>>> lookup, Func<string, Task<EffectOutcome<TResult>>> dispatch) =>
        Workflow.StepExternalAsync(name, lookup, dispatch);

    public Task<TResult> StepInTransactionAsync<TResult>(string name, DbConnection connection, Func<DbTransaction, Task<TResult>> effect) =>
        Workflow.StepInTransactionAsync(name, connection, effect);

    public Task StepInTransactionAsync(string name, DbConnection connection, Func<DbTransaction, Task> effect) => Workflow.StepInTransactionAsync(name, connection, async transaction =>
    {
        await effect(transaction).ConfigureAwait(false);
        return JobAttempt.Nothing;
    });

    public Task CompleteInTransactionAsync(DbConnection connection, Func<DbTransaction, Task> effect) => Workflow.CompleteInTransactionAsync(connection, effect);

    public override string ToString() => $"{Id} attempt {Attempt}";

    internal async Task<Outcome> FollowAsync(IAsyncEnumerable<JobCommand> commands)
    {
        await foreach (JobCommand command in commands.ConfigureAwait(false))
        {
            if (await command.ExecuteAsync(Workflow).ConfigureAwait(false) is { } outcome) return outcome;
        }

        return Outcome.Completed;
    }
}

internal sealed class JobAttempt(Protocol.Envelope delivered, JsonSerializerOptions json, ChannelWriter<Protocol.Request> requests)
{
    internal static readonly JsonElement Nothing = JsonElement.Parse("null"u8);

    private static readonly ActivitySource Activities = new("Zirbana");

    private readonly Lock _gate = new();

    private readonly Dictionary<uint, TaskCompletionSource<Protocol.Answer>> _pending = [];

    private readonly TaskCompletionSource _idle = new(TaskCreationOptions.RunContinuationsAsynchronously);

    private readonly CancellationTokenSource _cancellation = new();

    private readonly CancellationTokenSource _lease = new();

    private readonly AsyncLocal<uint?> _enclosing = new();

    private CancellationReason? _reason;

    private Exception? _failure;

    private uint _requests;

    private int _calls = 1;

    internal CancellationReason? Cancellation
    {
        get
        {
            lock (_gate) return _reason;
        }
    }

    // --- [DELIVERY]

    internal async Task RunAsync<TMessage>(string source, Func<Job<TMessage>, CancellationToken, Task<Outcome>> handler, Action<Job<JsonElement>, Exception> failed, CancellationToken stopping)
    {
        using Activity? activity = Activities.StartActivity($"process {source}", ActivityKind.Consumer, Sender());
        activity?.SetTag("messaging.operation.name", "process").SetTag("messaging.destination.name", source).SetTag("messaging.message.id", delivered.Id);
        Outcome outcome = await HandleAsync().ConfigureAwait(false);
        Leave();
        await _idle.Task.ConfigureAwait(false);
        Send(new Protocol.RequestComplete { Complete = new() { Delivery = delivered.Delivery, Outcome = outcome.Settle() } });

        async Task<Outcome> HandleAsync()
        {
            try
            {
                return await handler(Open(Payloads.Read<TMessage>(delivered.Payload, json)), _cancellation.Token).ConfigureAwait(false);
            }
            catch (OperationCanceledException cancelled) when (_cancellation.IsCancellationRequested || stopping.IsCancellationRequested && cancelled.CancellationToken == stopping)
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
            Job<JsonElement> job = Open(delivered.Payload);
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

    internal void Cancel(CancellationReason reason)
    {
        lock (_gate)
        {
            _reason ??= reason;
            _ = _cancellation.CancelAsync();
        }
    }

    internal void Revoke(CancellationReason reason)
    {
        lock (_gate)
        {
            Cancel(reason);
            _ = _lease.CancelAsync();
            foreach (TaskCompletionSource<Protocol.Answer> waiting in _pending.Values) waiting.TrySetCanceled(_cancellation.Token);
            _pending.Clear();
        }
    }

    internal void Answer(uint request, Protocol.Answer value) => Take(request)?.TrySetResult(value);

    internal void Refuse(uint request, string reason) => Take(request)?.TrySetException(new EngineException(reason, _failure));

    private Job<TMessage> Open<TMessage>(TMessage payload) =>
        new(delivered.Id, (int)delivered.Attempt, Instant(delivered.Enqueued), delivered.Headers, payload, delivered.Position, delivered.Deadline is { } deadline ? Instant(deadline) : null) { Delivery = this };

    private ActivityContext Sender()
    {
        DistributedContextPropagator.Current.ExtractTraceIdAndState(delivered.Headers, static (object? carrier, string name, out string? value, out IEnumerable<string>? values) =>
            (value, values) = (((IReadOnlyDictionary<string, string>)carrier!).FirstOrDefault(header => header.Key.Equals(name, StringComparison.OrdinalIgnoreCase)).Value, null), out string? parent, out string? state);
        ActivityContext.TryParse(parent, state, isRemote: true, out ActivityContext sender);
        return sender;
    }

    private static DateTimeOffset Instant(string text) => DateTimeOffset.Parse(text, CultureInfo.InvariantCulture);

    // --- [STEPS]

    internal Task<TResult> StepAsync<TResult>(string name, Func<Task<TResult>> effect) => PerformAsync<TResult>(new Protocol.OperationStep { Step = new() { Name = name } }, async (request, _) =>
        await RecordAsync(request, Payloads.Write(await effect().ConfigureAwait(false), json)).ConfigureAwait(false));

    internal Task<TResult> StepExternalAsync<TResult>(string name, Func<string, string?, Task<EffectOutcome<TResult>>> lookup, Func<string, Task<EffectOutcome<TResult>>> dispatch) =>
        PerformAsync<TResult>(new Protocol.OperationEffect { Effect = new() { Name = name } }, async (request, reserved) =>
        {
            (string key, string? saved) = (reserved.Key, reserved.Receipt);
            EffectOutcome<TResult> outcome = reserved.Unknown ? await CertainAsync(() => lookup(key, saved), key, saved).ConfigureAwait(false) : new EffectOutcome<TResult>.Absent();
            if (outcome is EffectOutcome<TResult>.Absent)
            {
                await AskAsync(request, Protocol.ActionName.Prepare).ConfigureAwait(false);
                outcome = await CertainAsync(() => dispatch(key), key, saved).ConfigureAwait(false);
            }

            ((JsonElement? result, Exception? fault), string? receipt) = outcome switch
            {
                EffectOutcome<TResult>.Applied applied => (Encode(applied.Result), applied.Receipt),
                EffectOutcome<TResult>.Unknown uncertain => ((null, null), uncertain.Receipt),
                EffectOutcome<TResult>.Absent => throw new InvalidOperationException($"The supplier did not apply effect {key}"),
            };
            Protocol.Answer answer = await CertainAsync(() => RecordAsync(request, result, receipt), key, receipt ?? saved, fault).ConfigureAwait(false);
            return answer is Protocol.AnswerOpened { Opened.Receipt: var latest } ? throw new EffectUnknownException(key, latest, fault) : answer;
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
            return (Payloads.Write(result, json), null);
        }
        catch (Exception fault)
        {
            return (null, fault);
        }
    }

    // --- [SUSPENSION]

    internal Task<TResult> SuspendAsync<TResult>(Protocol.Operation operation, Func<JsonElement, TResult> read) =>
        CallAsync(async request => read(Recorded(await OpenAsync(request, operation).ConfigureAwait(false))));

    internal SignalResult<TSignal> ReadSignal<TSignal>(JsonElement answer) =>
        answer.ValueKind is JsonValueKind.Object ? new SignalResult<TSignal>.Signal(Payloads.Read<TSignal>(answer.GetProperty("signal"u8), json)) : new SignalResult<TSignal>.Timeout();

    // --- [TRANSACTIONS]

    internal Task<TResult> StepInTransactionAsync<TResult>(string name, DbConnection connection, Func<DbTransaction, Task<TResult>> effect) =>
        PerformAsync<TResult>(new Protocol.OperationStep { Step = new() { Name = name } }, async (request, reserved) => await ConfirmAsync(request, await TransactAsync(connection, async (transaction, execute) =>
        {
            JsonElement result = Payloads.Write(await effect(transaction).ConfigureAwait(false), json);
            await AskAsync(request, Protocol.ActionName.Prepare).ConfigureAwait(false);
            await execute("SELECT jobs.finish_step($1::uuid, $2::uuid, $3::uuid, $4::jsonb) IS NOT NULL", [reserved.Key, result.GetRawText()]).ConfigureAwait(false);
        }).ConfigureAwait(false)).ConfigureAwait(false));

    internal Task CompleteInTransactionAsync(DbConnection connection, Func<DbTransaction, Task> effect) => CallAsync(async request =>
    {
        await OpenAsync(request, Protocol.OperationCompletion.Completion).ConfigureAwait(false);
        Exception? lost = await TransactAsync(connection, async (transaction, execute) =>
        {
            await effect(transaction).ConfigureAwait(false);
            if (await execute("SELECT jobs.complete($1::uuid, $2::uuid)", []).ConfigureAwait(false) is not true)
                throw new EngineException($"An earlier transaction already completed job {delivered.Id}");
        }).ConfigureAwait(false);
        if (lost is not null) await ConfirmAsync(request, lost).ConfigureAwait(false);
        return Nothing;
    });

    private async Task<Exception?> TransactAsync(DbConnection connection, Func<DbTransaction, Func<string, string[], Task<object?>>, Task> update)
    {
        CancellationToken lease = _lease.Token;
        await using DbTransaction transaction = await connection.BeginTransactionAsync(lease).ConfigureAwait(false);
        await ExecuteAsync("SELECT jobs.open_operation($1::uuid, $2::uuid)", []).ConfigureAwait(false);
        lease.ThrowIfCancellationRequested();
        await update(transaction, ExecuteAsync).ConfigureAwait(false);
        lease.ThrowIfCancellationRequested();
        try
        {
            await transaction.CommitAsync(lease).ConfigureAwait(false);
            return null;
        }
        catch (Exception lost) when ((State(lost) ?? "08")[..2] is "08" or "57" or "58" or "XX")
        {
            return lost;
        }

        Task<object?> ExecuteAsync(string sql, string[] values) => ScalarQuery.SelectAsync<object?>(connection, transaction, sql, [delivered.Id, delivered.Delivery, .. values], lease);
    }

    private async Task<Protocol.Answer> ConfirmAsync(uint request, Exception? lost)
    {
        Protocol.Answer answer;
        try
        {
            answer = await AskAsync(request, Protocol.ActionName.Read).ConfigureAwait(false);
        }
        catch (Exception cause) when (lost is not null)
        {
            throw new CommitUnknownException(delivered.Id, delivered.Delivery, new AggregateException(lost, cause));
        }

        if (answer is Protocol.AnswerRecorded) return answer;
        if (lost is not null) ExceptionDispatchInfo.Throw(lost);
        throw new CommitUnknownException(delivered.Id, delivered.Delivery);
    }

    // --- [CALLS]

    private Task<TResult> PerformAsync<TResult>(Protocol.Operation operation, Func<uint, Protocol.Reservation, Task<Protocol.Answer>> effect) => CallAsync(async request =>
    {
        Protocol.Answer answer = await OpenAsync(request, operation).ConfigureAwait(false);
        if (answer is Protocol.AnswerOpened { Opened: var reserved })
        {
            _enclosing.Value = request;
            answer = await effect(request, reserved).ConfigureAwait(false);
        }

        return Payloads.Read<TResult>(Recorded(answer), json);
    });

    private async Task<TResult> CallAsync<TResult>(Func<uint, Task<TResult>> run)
    {
        uint request = Enter();
        try
        {
            TResult result = await run(request).ConfigureAwait(false);
            Send(new Protocol.RequestEnd { End = new() { Delivery = delivered.Delivery, Request = request } });
            return result;
        }
        catch (Exception error)
        {
            lock (_gate) _failure ??= error;
            Send(new Protocol.RequestEnd { End = new() { Delivery = delivered.Delivery, Request = request, Failure = new() { Reason = Describe(error), Code = State(error) } } });
            throw;
        }
        finally
        {
            Leave();
        }
    }

    private Task<Protocol.Answer> OpenAsync(uint request, Protocol.Operation operation) => AskAsync(request, new Protocol.ActionOpen { Open = new() { Operation = operation, Within = _enclosing.Value } });

    private Task<Protocol.Answer> RecordAsync(uint request, JsonElement? result, string? receipt = null) => AskAsync(request, new Protocol.ActionRecord { Record = new() { Result = result, Receipt = receipt } });

    private Task<Protocol.Answer> AskAsync(uint request, Protocol.Action action)
    {
        lock (_gate)
        {
            if (_lease.IsCancellationRequested) return Task.FromCanceled<Protocol.Answer>(_cancellation.Token);
            TaskCompletionSource<Protocol.Answer> waiting = _pending[request] = new(TaskCreationOptions.RunContinuationsAsynchronously);
            requests.TryWrite(new Protocol.RequestCall { Call = new() { Delivery = delivered.Delivery, Request = request, Action = action } });
            return waiting.Task;
        }
    }

    private TaskCompletionSource<Protocol.Answer>? Take(uint request)
    {
        lock (_gate) return _pending.Remove(request, out TaskCompletionSource<Protocol.Answer>? waiting) ? waiting : null;
    }

    private void Send(Protocol.Request request)
    {
        lock (_gate)
        {
            if (!_lease.IsCancellationRequested) requests.TryWrite(request);
        }
    }

    private uint Enter()
    {
        lock (_gate)
        {
            if (_calls == 0) throw new InvalidOperationException($"Job {delivered.Id} already ended");
            _calls++;
            return ++_requests;
        }
    }

    private void Leave()
    {
        lock (_gate)
        {
            if (--_calls == 0) _idle.SetResult();
        }
    }

    private static JsonElement Recorded(Protocol.Answer answer) =>
        answer is Protocol.AnswerRecorded { Recorded: var recorded } ? recorded : throw new JsonException("The engine recorded no result for this call");

    private static string? State(Exception? error) => error switch
    {
        null => null,
        DbException { SqlState: { } state } => state,
        AggregateException group => group.InnerExceptions.Select(State).FirstOrDefault(static state => state is not null),
        _ => State(error.InnerException),
    };

    private static string Describe(Exception error) => $"{error.GetType()}: {error.Message}";
}
