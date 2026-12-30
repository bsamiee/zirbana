using System.Collections.Concurrent;
using System.Data.Common;
using System.Diagnostics;
using System.Globalization;
using System.Runtime.CompilerServices;
using System.Text.Json;
using Zirbana;

// --- [TYPES] ---------------------------------------------------------------------------

internal sealed record Order(string Card);

internal sealed class Nested(Nested? inner)
{
    public Nested? Inner { get; } = inner;
}

internal sealed class Play(string failure, CancellationTokenSource stop)
{
    private int _reported;

    public ConcurrentQueue<string> Reasons { get; } = new();

    public ConcurrentQueue<string> Effects { get; } = new();

    public ConcurrentQueue<object?> Results { get; } = new();

    public ConcurrentQueue<object> Caught { get; } = new();

    public object Observe(bool failed) => new { failed, reported = _reported, reasons = Reasons, effects = Effects, results = Results, caught = Caught };

    public void Report(Job<JsonElement> job, Exception error) => Interlocked.Increment(ref _reported);

    public IAsyncEnumerable<JobCommand> HandleAsync(Job<JsonElement> job, CancellationToken cancelled) => FollowAsync(job.Payload[job.Attempt - 1], job, cancelled);

    // --- [PAUSES]

    private async IAsyncEnumerable<JobCommand> FollowAsync(JsonElement words, Job<JsonElement> job, [EnumeratorCancellation] CancellationToken cancelled)
    {
        foreach (JsonElement word in words.EnumerateArray())
        {
            (string kind, JsonElement subject) = Read(word);
            switch (kind)
            {
                case "sleep":
                    try
                    {
                        yield return JobCommand.Sleep(Span(subject));
                    }
                    finally
                    {
                        Note(job);
                    }

                    break;
                case "wait":
                    SignalWait<JsonElement> wait = JobCommand.Wait<JsonElement>(subject.GetString()!, Span(word.GetProperty("timeout")));
                    yield return wait;
                    Results.Enqueue(wait.Result is SignalResult<JsonElement>.Signal { Payload: var signal } ? new { signal } : "timeout");
                    break;
                case "answers":
                    yield return subject.TryGetProperty("retry", out JsonElement retry)
                        ? Outcome.Retry(Span(retry.GetProperty("delay")))
                        : Outcome.Failed(subject.GetProperty("failed").TryGetProperty("reason", out JsonElement reason) ? reason.GetString() : null);
                    break;
                case "try":
                    await using (IAsyncEnumerator<JobCommand> attempted = FollowAsync(subject, job, cancelled).GetAsyncEnumerator(cancelled))
                        while (await AttemptAsync(attempted)) yield return attempted.Current;

                    break;
                case "together":
                    Task[] running = [.. subject.EnumerateArray().Where(static each => Read(each).Kind is not "sleep").Select(each => ActAsync(each, job, cancelled))];
                    await foreach (JobCommand command in FollowAsync(JsonSerializer.SerializeToElement(subject.EnumerateArray().Where(static each => Read(each).Kind is "sleep")), job, cancelled)) yield return command;
                    await Task.WhenAll(running);
                    break;
                default:
                    await ActAsync(word, job, cancelled);
                    break;
            }
        }
    }

    private async Task<bool> AttemptAsync(IAsyncEnumerator<JobCommand> attempted)
    {
        try
        {
            return await attempted.MoveNextAsync();
        }
        catch (EffectUnknownException error)
        {
            Caught.Enqueue(new { effect = error.Key, receipt = error.Receipt });
        }
        catch (CommitUnknownException error)
        {
            Caught.Enqueue(new { job = error.Job, delivery = error.Delivery });
        }
        catch (DbException error)
        {
            Caught.Enqueue(new { state = error.SqlState });
        }
        catch (Exception error) when (error is IOException or InvalidOperationException or OperationCanceledException)
        {
        }

        return false;
    }

    // --- [ACTIONS]

    private async Task ActAsync(JsonElement word, Job<JsonElement> job, CancellationToken cancelled)
    {
        (string kind, JsonElement subject) = Read(word);
        switch (kind)
        {
            case "stop":
                stop.Cancel();
                break;
            case "fail":
                throw new IOException(failure);
            case "describe":
                Results.Enqueue(new { id = job.Id, attempt = job.Attempt, position = job.Position, deadline = job.Deadline is { } deadline ? Text(deadline) : null, headers = job.Headers });
                break;
            case "trace":
                Results.Enqueue(Activity.Current?.TraceId.ToString());
                break;
            case "hold" or "absorb":
                try
                {
                    await Task.Delay(Timeout.Infinite, cancelled);
                }
                catch (OperationCanceledException)
                {
                    await Task.Yield();
                    Note(job);
                    if (kind is "hold") throw;
                }

                break;
            case "step":
                Results.Enqueue(await job.StepAsync(subject.GetString()!, async () =>
                {
                    await AskAsync(subject.GetString()!);
                    return word.TryGetProperty("returns", out JsonElement returned) ? returned : throw new IOException(failure);
                }));
                break;
            case "effect":
                Results.Enqueue(await job.StepExternalAsync(subject.GetString()!, (key, receipt) => SupplyAsync("lookup", key, receipt), key => SupplyAsync("dispatch", key)));
                break;
            case "commit":
                await using (ScriptedConnection connection = new(word, failure))
                {
                    if (subject.GetString() is "completion") await job.CompleteInTransactionAsync(connection, _ => AskAsync("completion"));
                    else
                    {
                        Results.Enqueue(await job.StepInTransactionAsync(subject.GetString()!, connection, async _ =>
                        {
                            await AskAsync(subject.GetString()!);
                            return word.GetProperty("returns");
                        }));
                    }
                }

                break;
            default:
                throw new InvalidDataException(kind);
        }

        async Task AskAsync(params string?[] call)
        {
            Effects.Enqueue(string.Join(' ', call.Where(static part => part is not null)));
            foreach (JsonElement asked in word.TryGetProperty("asks", out JsonElement asks) ? asks.EnumerateArray() : default) await ActAsync(asked, job, cancelled);
        }

        async Task<EffectOutcome<JsonElement>> SupplyAsync(string call, params string?[] reserved)
        {
            await AskAsync([call, .. reserved]);
            JsonElement reply = word.GetProperty(call);
            if (reply.ValueKind is JsonValueKind.String) return reply.GetString() is "absent" ? new EffectOutcome<JsonElement>.Absent() : throw new IOException(failure);
            string? receipt = reply.TryGetProperty("receipt", out JsonElement given) ? given.GetString() : null;
            return reply.TryGetProperty("result", out JsonElement paid) ? new EffectOutcome<JsonElement>.Applied(paid, receipt) : new EffectOutcome<JsonElement>.Unknown(receipt);
        }
    }

    private void Note(Job<JsonElement> job)
    {
        if (job.Cancellation is { } reason) Reasons.Enqueue(reason.ToString().ToLowerInvariant());
    }

    // --- [WORDS]

    private static (string Kind, JsonElement Subject) Read(JsonElement word) =>
        word.ValueKind is JsonValueKind.String ? (word.GetString()!, default) : word.EnumerateObject().Select(static field => (field.Name, field.Value)).First();

    internal static TimeSpan Span(JsonElement text) => TimeSpan.FromMicroseconds(long.Parse(text.GetString()!.AsSpan()[..^2]));

    internal static string Text(DateTimeOffset instant) => instant.UtcDateTime.ToString("yyyy-MM-dd'T'HH:mm:ss.fff'Z'", CultureInfo.InvariantCulture);
}

// --- [OPERATIONS] ----------------------------------------------------------------------

internal static class Handlers
{
    public static async Task<object> PlayAsync(string contract, string[] folders)
    {
        using ActivityListener listener = new()
        {
            ShouldListenTo = static source => source.Name is "Zirbana",
            Sample = static (ref ActivityCreationOptions<ActivityContext> _) => ActivitySamplingResult.AllDataAndRecorded,
        };
        ActivitySource.AddActivityListener(listener);
        using JsonDocument shared = await ReadAsync(contract);
        return await Task.WhenAll(folders.Select(folder => PlayRowAsync(folder, shared.RootElement)));
    }

    public static async Task<object> ReadTypesAsync(string folder)
    {
        List<string> cards = [];
        List<string> reported = [];
        int refused = 0;
        QueueReceiverConnection<Order> queue = new(new("postgres", "postgresql://direct", "postgresql://pool", "receipts", false));
        await new Engine { Directory = folder, Executable = "node" }.WorkAsync(queue, HandleAsync, new() { Json = JsonSerializerOptions.Web, Failed = (job, error) => reported.Add(error is JsonException ? job.Id : error.ToString()) });
        return new { cards, refused, reported };

        async IAsyncEnumerable<JobCommand> HandleAsync(Job<Order> job, [EnumeratorCancellation] CancellationToken cancelled)
        {
            cards.Add(job.Payload.Card);
            if (job.Payload.Card is not "stale") yield break;
            try
            {
                await job.StepAsync<int>("reserve", () => throw new InvalidOperationException());
            }
            catch (JsonException)
            {
                refused++;
            }

            yield return JobCommand.Wait<int>("approved", TimeSpan.FromMinutes(1));
        }
    }

    public static async Task<object> LoseReportAsync(string folder)
    {
        InvalidDataException handler = new();
        ObjectDisposedException report = new(nameof(WorkOptions.Failed));
        QueueReceiverConnection queue = new("postgres", "postgresql://direct", "postgresql://pool", "receipts", false);
        try
        {
            await new Engine { Directory = folder, Executable = "node" }.WorkAsync(queue, (_, _) => Task.FromException(handler), new() { Failed = (_, _) => throw report });
            return "nothing";
        }
        catch (AggregateException error)
        {
            return error.InnerExceptions.Select(inner => inner == handler ? "handler" : inner == report ? "report" : inner.ToString()).ToArray();
        }
    }

    public static async Task<object> FailBesidePauseAsync(string folder)
    {
        InvalidDataException thrown = new();
        List<bool> reported = [];
        QueueReceiverConnection queue = new("postgres", "postgresql://direct", "postgresql://pool", "receipts", false);
        await new Engine { Directory = folder, Executable = "node" }.WorkAsync(queue, HandleAsync, new() { Failed = (_, error) => reported.Add(error is EngineException && error.InnerException == thrown) });
        return reported;

        async IAsyncEnumerable<JobCommand> HandleAsync(Job<JsonElement> job, [EnumeratorCancellation] CancellationToken cancelled)
        {
            Task charged = job.StepAsync("charge", () => Task.FromException(thrown));
            yield return JobCommand.Sleep(TimeSpan.FromMinutes(1));
            await charged;
        }
    }

    public static async Task<object> SendAsync(string path)
    {
        using JsonDocument tables = await ReadAsync(path);
        List<object> seen = [];
        foreach (JsonElement table in tables.RootElement.EnumerateArray())
        {
            QueueSenderConnection<JsonElement> sender = new(new("elsewhere", "", "", "uploads", false), table.GetProperty("schema").GetRawText());
            string?[] admitted = await Task.WhenAll(table.GetProperty("admitted").EnumerateArray().Select(payload => RefuseAsync(sender, payload)));
            string?[] refused = await Task.WhenAll(table.GetProperty("refused").EnumerateArray().Select(row => RefuseAsync(sender, row.GetProperty("payload"))));
            seen.Add(new { admitted, refused });
        }

        return seen;

        static async Task<string?> RefuseAsync(QueueSenderConnection<JsonElement> sender, JsonElement payload)
        {
            try
            {
                await sender.SendAsync(null!, payload);
                return "sent";
            }
            catch (ArgumentException error)
            {
                return error.Message;
            }
            catch (NotSupportedException)
            {
                return null;
            }
        }
    }

    public static async Task<object> NestAsync(int depth, JsonSerializerOptions? json)
    {
        QueueSenderConnection<Nested> sender = new(new("elsewhere", "", "", "uploads", false), """{"type":"object"}""");
        try
        {
            return await sender.SendAsync(null!, Enumerable.Range(1, depth).Aggregate(new Nested(null), static (inner, _) => new(inner)), json: json);
        }
        catch (NotSupportedException)
        {
            return "admitted";
        }
        catch (ArgumentException refused)
        {
            return refused.Message;
        }
    }

    internal static async Task<JsonDocument> ReadAsync(string path) => JsonDocument.Parse(await File.ReadAllTextAsync(path), new() { MaxDepth = int.MaxValue });

    private static async Task<object> PlayRowAsync(string folder, JsonElement contract)
    {
        using JsonDocument row = await ReadAsync(Path.Join(folder, "work.json"));
        using CancellationTokenSource stop = new();
        Play play = new(contract.GetProperty("failure").GetString()!, stop);
        JsonElement opening = contract.GetProperty("opening");
        (JsonElement source, JsonElement worker) = (opening.GetProperty("source"), opening.GetProperty("worker"));
        (string url, string pool, string name) = (source.GetProperty("url").GetString()!, source.GetProperty("pool_url").GetString()!, source.GetProperty("name").GetString()!);
        string message = worker.GetProperty("message").GetRawText();
        IEnumerable<JsonProperty> stated = [.. worker.GetProperty("origin").EnumerateObject(), .. worker.EnumerateObject().Where(static part => part.NameEquals("replica"))];
        Dictionary<string, string> environment = stated.ToDictionary(static part => $"ZIRBANA_{part.Name.ToUpperInvariant()}", static part => part.Value.GetString()!);
        Engine engine = new() { Directory = folder, Executable = "node", Environment = environment };
        try
        {
            if (row.RootElement.TryGetProperty("group", out JsonElement group))
            {
                string[] reader = group.GetProperty("name").GetString()!.Split('/');
                InitialPosition from = InitialPosition.At(group.GetProperty("from").GetProperty("at").GetInt64());
                await engine.SubscribeAsync(
                    new StreamConnection<JsonElement>(new("postgres", url, pool, name, reader[0], false), message), reader[1], play.HandleAsync, (SubscribeOptions)Configure(new SubscribeOptions { From = from }), stop.Token);
            }
            else
            {
                Schedule[] schedules = row.RootElement.TryGetProperty("schedules", out JsonElement planned) ? planned.Deserialize<Schedule[]>(JsonSerializerOptions.Web)! : [];
                await engine.WorkAsync(
                    new QueueReceiverConnection<JsonElement>(new("postgres", url, pool, name, false), message), play.HandleAsync, (WorkOptions)Configure(new WorkOptions { Schedules = schedules }), stop.Token);
            }

            return play.Observe(failed: false);
        }
        catch (EngineException)
        {
            return play.Observe(failed: true);
        }

        WorkerOptions Configure(WorkerOptions options)
        {
            JsonElement retry = worker.GetProperty("retry");
            return options with
            {
                Slots = opening.GetProperty("slots").GetUInt16(),
                Timeout = Play.Span(worker.GetProperty("timeout")),
                GracePeriod = Play.Span(worker.GetProperty("grace_period")),
                Retry = new() { Attempts = retry.GetProperty("attempts").GetUInt32(), Initial = Play.Span(retry.GetProperty("initial")), Cap = Play.Span(retry.GetProperty("cap")), Jitter = retry.GetProperty("jitter").GetBoolean() },
                Version = worker.GetProperty("version").GetString(),
                Failed = play.Report,
            };
        }
    }
}
