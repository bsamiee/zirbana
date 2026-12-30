using System.Collections.Concurrent;
using System.Diagnostics;
using System.IO.Pipelines;
using System.Text.Json;
using System.Text.Json.Serialization;
using System.Threading.Channels;

namespace Zirbana;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [REQUESTS]

internal sealed record FixtureRequest(int Id, FixtureParameters Params)
{
    public string Jsonrpc => "2.0";

    public string Method => Params switch
    {
        AppAcquisition or ResourceAcquisition => "acquire",
        FixtureOperation => "perform",
        FixtureRelease => "release",
        null => throw new UnreachableException(),
    };
}

[JsonUnion(TypeClassifier = typeof(FixtureParametersClassifier))]
internal union FixtureParameters(AppAcquisition, ResourceAcquisition, FixtureOperation, FixtureRelease);

internal sealed class FixtureParametersClassifier : Operations.AlternativeClassifier<FixtureParameters>
{
    protected override Type? Select(JsonElement value) => value switch
    {
        _ when value.TryGetProperty("app"u8, out _) => typeof(AppAcquisition),
        _ when value.TryGetProperty("resources"u8, out _) => typeof(ResourceAcquisition),
        _ when value.TryGetProperty("action"u8, out _) => typeof(FixtureOperation),
        _ when value.TryGetProperty("handle"u8, out _) => typeof(FixtureRelease),
        _ => null,
    };
}

internal sealed record AppAcquisition(string App, FixtureIsolation Instance);

internal sealed record ResourceAcquisition(IReadOnlyList<RequestedResource> Resources, FixtureIsolation Instance);

internal sealed record RequestedResource(string Key, JsonElement Request, JsonElement? Local = null);

[JsonConverter(typeof(JsonStringEnumConverter<FixtureIsolation>))]
internal enum FixtureIsolation
{
    [JsonStringEnumMemberName("shared")]
    Shared,
    [JsonStringEnumMemberName("own")]
    Own,
}

internal sealed record FixtureOperation(long Handle, FixtureAction Action);

[JsonUnion(TypeClassifier = typeof(JsonUnionTypeStructuralClassifier))]
internal union FixtureAction(ProcessAction, ResourceAction);

internal sealed record ProcessAction(string Process, FixtureVerb Operation);

internal sealed record ResourceAction(string Resource, FixtureVerb Operation);

[JsonConverter(typeof(JsonStringEnumConverter<FixtureVerb>))]
internal enum FixtureVerb
{
    [JsonStringEnumMemberName("stop")]
    Stop,
    [JsonStringEnumMemberName("crash")]
    Crash,
    [JsonStringEnumMemberName("start")]
    Start,
}

internal sealed record FixtureRelease(long Handle);

// --- [REPLIES]

internal sealed record FixtureReply(int? Id, JsonElement Result = default, FixtureRefusal? Error = null);

internal sealed record FixtureRefusal(int Code, string Message, RefusalData Data = default);

internal union RefusalData(string, RefusalClass);

internal sealed record RefusalClass(Operations.FailureClass Class);

internal sealed record Lease(long Handle, LeasedValues Values);

internal sealed record LeasedValues(
    IReadOnlyDictionary<string, IReadOnlyDictionary<string, string>> Resources,
    IReadOnlyDictionary<string, string> Variables,
    IReadOnlyDictionary<string, IReadOnlyDictionary<string, string>>? Processes = null);

[JsonSourceGenerationOptions(JsonSerializerDefaults.Web, DefaultIgnoreCondition = JsonIgnoreCondition.WhenWritingNull)]
[JsonSerializable(typeof(FixtureRequest))]
[JsonSerializable(typeof(FixtureReply))]
[JsonSerializable(typeof(Lease))]
internal sealed partial class FixtureJson : JsonSerializerContext;

// --- [SUBJECTS]

internal closed record FixtureSubject
{
    internal sealed record App(string Name) : FixtureSubject;

    internal sealed record Resources(IReadOnlyList<Resource> Stated) : FixtureSubject;

    internal FixtureParameters Acquire(FixtureIsolation instance) => this switch
    {
        App(var name) => new AppAcquisition(name, instance),
        Resources(var stated) => new ResourceAcquisition([.. stated.Select(Request)], instance),
    };

    internal bool Holds(Resource resource) => this switch
    {
        App(var name) => resource.App == name,
        Resources(var stated) => stated.Any(leased => (leased.App, leased.Key) == (resource.App, resource.Key)),
    };

    private static RequestedResource Request(Resource resource) => new(
        resource.Key,
        JsonElement.Parse(resource.Request ?? throw new ArgumentException($"{resource.Variable} has no server that a fixture could start. Lease `Resources.App` to run a process", nameof(resource))),
        resource.Local is { } local ? JsonElement.Parse(local) : null);
}

// --- [FIXTURES]

public sealed class FixtureException : EngineException
{
    internal FixtureException(FixtureRefusal refusal) : base(refusal.Data is string field ? $"{refusal.Message} ({field})" : refusal.Message) =>
        (Code, Field, Class) = (refusal.Code, refusal.Data is string path ? path : null, refusal.Data is RefusalClass { Class: var asked } ? asked : null);

    public int Code { get; }

    public string? Field { get; }

    public Operations.FailureClass? Class { get; }
}

public class Fixture : IAsyncDisposable
{
    private readonly Engine.FixtureSession _session;

    private readonly Lease _lease;

    private readonly FixtureSubject _subject;

    private Task? _release;

    internal Fixture(Engine.FixtureSession session, Lease lease, FixtureSubject subject)
    {
        (_session, _lease, _subject) = (session, lease, subject);
        if (subject is FixtureSubject.Resources(var stated))
            foreach (Resource resource in stated) Find(resource);
    }

    public IReadOnlyDictionary<string, string> Variables => _lease.Values.Variables;

    public Task StopAsync<T>(Process<T> process, CancellationToken cancellationToken = default) => OperateAsync(FixtureVerb.Stop, process, cancellationToken);

    public Task CrashAsync<T>(Process<T> process, CancellationToken cancellationToken = default) => OperateAsync(FixtureVerb.Crash, process, cancellationToken);

    public Task StartAsync<T>(Process<T> process, CancellationToken cancellationToken = default) => OperateAsync(FixtureVerb.Start, process, cancellationToken);

    public Task ReleaseAsync() => _release ??= _session.AskAsync(new FixtureRelease(_lease.Handle));

    public async ValueTask DisposeAsync()
    {
        try
        {
            await ReleaseAsync().ConfigureAwait(false);
        }
        catch (EngineException unreleased)
        {
            await Console.Error.WriteLineAsync($"A fixture was not released: {unreleased.Message}").ConfigureAwait(false);
        }
    }

    internal T Read<T>(Resource<T> resource)
    {
        IReadOnlyDictionary<string, string> values = Find(resource);
        return resource.Read(name => values.GetValueOrDefault(name[(resource.Variable.Length + 1)..]));
    }

    private protected Task OperateAsync(FixtureVerb verb, Resource? resource, CancellationToken cancellationToken)
    {
        Resource target = resource ?? (_subject is FixtureSubject.Resources([var only]) ? only : throw new ArgumentNullException(nameof(resource), "Name the resource to act on, as this fixture has more than one"));
        Find(target);
        FixtureAction action = target is IProcess ? new ProcessAction(target.Key, verb) : new ResourceAction(target.Key, verb);
        return _session.AskAsync(new FixtureOperation(_lease.Handle, action)).WaitAsync(cancellationToken);
    }

    private IReadOnlyDictionary<string, string> Find(Resource resource)
    {
        IReadOnlyDictionary<string, IReadOnlyDictionary<string, string>>? leased = resource is IProcess ? _lease.Values.Processes : _lease.Values.Resources;
        return (_subject.Holds(resource) ? leased?.GetValueOrDefault(resource.Key) : null) ?? throw new KeyNotFoundException($"This fixture has no `{resource.Key}` of `{resource.App}`");
    }
}

public sealed class OwnFixture : Fixture
{
    internal OwnFixture(Engine.FixtureSession session, Lease lease, FixtureSubject subject) : base(session, lease, subject)
    {
    }

    public Task StopAsync(Resource? resource = null, CancellationToken cancellationToken = default) => OperateAsync(FixtureVerb.Stop, resource, cancellationToken);

    public Task CrashAsync(Resource? resource = null, CancellationToken cancellationToken = default) => OperateAsync(FixtureVerb.Crash, resource, cancellationToken);

    public Task StartAsync(Resource? resource = null, CancellationToken cancellationToken = default) => OperateAsync(FixtureVerb.Start, resource, cancellationToken);
}

// --- [OPERATIONS] ----------------------------------------------------------------------

public static class FixtureConnections
{
    extension<T>(Fixture fixture)
    {
        public T this[Resource<T> resource] => fixture.Read(resource);
    }
}

public static class LeasedQueues
{
    extension(Resource<QueueSenderConnection> resource)
    {
        public Resource<QueueConnection> Queue => Join(resource, Whole);
    }

    extension(Resource<QueueReceiverConnection> resource)
    {
        public Resource<QueueConnection> Queue => Join(resource, Whole);
    }

    extension<TMessage>(Resource<QueueSenderConnection<TMessage>> resource)
    {
        public Resource<QueueConnection<TMessage>> Queue => Join(resource, static side => new QueueConnection<TMessage>(Whole(side.Connection), side.Message));
    }

    extension<TMessage>(Resource<QueueReceiverConnection<TMessage>> resource)
    {
        public Resource<QueueConnection<TMessage>> Queue => Join(resource, static side => new QueueConnection<TMessage>(Whole(side.Connection), side.Message));
    }

    private static Resource<TQueue> Join<TSide, TQueue>(Resource<TSide> side, Func<TSide, TQueue> join) =>
        new(side.App, side.Key, side.Variable, (variables, _) => join(side.Find(variables)), side.Request, side.Local);

    private static QueueConnection Whole(QueueSenderConnection side) => new(side.Store, side.Url, side.PoolUrl, side.Name, side.Tls);

    private static QueueConnection Whole(QueueReceiverConnection side) => new(side.Store, side.Url, side.PoolUrl, side.Name, side.Tls);
}

public sealed partial class Engine
{
    private static readonly Dictionary<(string Executable, string Directory, string Environment), FixtureSession> Sessions = [];

    public Task<Fixture> FixtureAsync(IReadOnlyList<Resource> resources, CancellationToken cancellationToken = default) => LeaseAsync(new FixtureSubject.Resources(resources), cancellationToken);

    public Task<Fixture> FixtureAsync(BackendApp app, CancellationToken cancellationToken = default) => LeaseAsync(new FixtureSubject.App(app.Name), cancellationToken);

    public Task<OwnFixture> OwnFixtureAsync(IReadOnlyList<Resource> resources, CancellationToken cancellationToken = default) => LeaseOwnAsync(new FixtureSubject.Resources(resources), cancellationToken);

    public Task<OwnFixture> OwnFixtureAsync(BackendApp app, CancellationToken cancellationToken = default) => LeaseOwnAsync(new FixtureSubject.App(app.Name), cancellationToken);

    private Task<Fixture> LeaseAsync(FixtureSubject subject, CancellationToken cancellationToken) =>
        AcquireAsync(subject.Acquire(FixtureIsolation.Shared), (session, lease) => new Fixture(session, lease, subject), cancellationToken);

    private Task<OwnFixture> LeaseOwnAsync(FixtureSubject subject, CancellationToken cancellationToken) =>
        AcquireAsync(subject.Acquire(FixtureIsolation.Own), (session, lease) => new OwnFixture(session, lease, subject), cancellationToken);

    private async Task<TFixture> AcquireAsync<TFixture>(FixtureParameters request, Func<FixtureSession, Lease, TFixture> create, CancellationToken cancellationToken)
        where TFixture : Fixture
    {
        cancellationToken.ThrowIfCancellationRequested();
        FixtureSession session = Connect();
        Task<Lease> acquiring = ReadLeaseAsync();
        try
        {
            return create(session, await acquiring.WaitAsync(cancellationToken).ConfigureAwait(false));
        }
        catch
        {
            _ = ReleaseAsync();
            throw;
        }

        async Task<Lease> ReadLeaseAsync() => (await session.AskAsync(request).ConfigureAwait(false)).Deserialize(FixtureJson.Default.Lease)!;

        async Task ReleaseAsync()
        {
            await ((Task)acquiring).ConfigureAwait(ConfigureAwaitOptions.SuppressThrowing);
            if (acquiring.IsCompletedSuccessfully) await ((Task)session.AskAsync(new FixtureRelease(acquiring.Result.Handle))).ConfigureAwait(ConfigureAwaitOptions.SuppressThrowing);
        }
    }

    private FixtureSession Connect()
    {
        string variables = string.Join('\n', Environment.OrderBy(static variable => variable.Key, StringComparer.Ordinal));
        string directory = Path.TrimEndingDirectorySeparator(Path.GetFullPath(Directory, System.Environment.CurrentDirectory));
        (string, string, string) key = (Executable, directory, variables);
        lock (Sessions)
        {
            return Sessions.TryGetValue(key, out FixtureSession? session) && session.IsOpen ? session : (Sessions[key] = new(Attach("hold")));
        }
    }

    internal sealed class FixtureSession
    {
        private readonly Channel<FixtureRequest> _requests = Channel.CreateUnbounded<FixtureRequest>();

        private readonly ConcurrentDictionary<int, TaskCompletionSource<JsonElement>> _replies = [];

        private readonly Task<EngineException> _ended;

        private int _last;

        internal FixtureSession(System.Diagnostics.Process engine) => _ended = ServeAsync(engine);

        internal bool IsOpen { get; private set; } = true;

        internal async Task<JsonElement> AskAsync(FixtureParameters parameters)
        {
            int id = Interlocked.Increment(ref _last);
            TaskCompletionSource<JsonElement> reply = _replies[id] = new(TaskCreationOptions.RunContinuationsAsynchronously);
            if (!_requests.Writer.TryWrite(new(id, parameters))) throw await _ended.ConfigureAwait(false);
            return await reply.Task.ConfigureAwait(false);
        }

        private async Task<EngineException> ServeAsync(System.Diagnostics.Process engine)
        {
            Exception? fault;
            try
            {
                PipeReader output = PipeReader.Create(engine.StandardOutput.BaseStream, new(leaveOpen: true));
                Task sending = SendAsync(engine.StandardInput.BaseStream, default, _requests.Reader, FixtureJson.Default.FixtureRequest);
                fault = await AnswerAsync(output).ConfigureAwait(false);
                Close();
                await sending.ConfigureAwait(ConfigureAwaitOptions.SuppressThrowing);
                await output.CompleteAsync().ConfigureAwait(false);
                fault ??= sending.Exception?.InnerException;
            }
            catch (Exception unexpected)
            {
                fault = unexpected;
            }

            Close();
            ProcessExitStatus status = await EndAsync(engine).ConfigureAwait(false);
            EngineException cause = fault switch
            {
                null => new($"The engine ended with {status} before it answered. It wrote the cause to standard error"),
                EngineException known => known,
                _ => new($"The exchange with the engine failed: {fault.Message}", fault),
            };
            foreach (TaskCompletionSource<JsonElement> reply in _replies.Values) reply.TrySetException(cause);
            return cause;
        }

        private void Close()
        {
            IsOpen = false;
            _requests.Writer.TryComplete();
        }

        private async Task<EngineException?> AnswerAsync(PipeReader output)
        {
            string line = "";
            try
            {
                await foreach (string read in LinesAsync(output).ConfigureAwait(false))
                {
                    line = read;
                    FixtureReply? reply = JsonSerializer.Deserialize(line, FixtureJson.Default.FixtureReply);
                    if (reply is not { Id: { } id } || !_replies.TryRemove(id, out TaskCompletionSource<JsonElement>? asked)) return new($"The engine refused a request it could not read: {line}");
                    if (reply.Error is { } refusal) asked.TrySetException(new FixtureException(refusal));
                    else asked.TrySetResult(reply.Result);
                }

                return null;
            }
            catch (JsonException source)
            {
                return new($"The engine wrote a line this package cannot read: {line}", source);
            }
        }
    }
}
