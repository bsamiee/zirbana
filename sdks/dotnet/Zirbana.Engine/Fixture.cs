using System.Collections.Concurrent;
using System.Diagnostics;
using System.IO.Pipelines;
using System.Text.Json;
using System.Text.Json.Nodes;
using System.Text.Json.Serialization;
using System.Threading.Channels;

namespace Zirbana;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [PROTOCOL]

internal sealed record FixtureRefusal(int Code, string Message, JsonElement? Data = null);

internal sealed record FixtureReply(int? Id, JsonElement Result = default, FixtureRefusal? Error = null);

internal sealed record LeasedValues(
    IReadOnlyDictionary<string, IReadOnlyDictionary<string, string>> Resources,
    IReadOnlyDictionary<string, string> Variables,
    IReadOnlyDictionary<string, IReadOnlyDictionary<string, string>>? Processes = null);

internal sealed record Lease(long Handle, LeasedValues Values)
{
    internal IReadOnlyDictionary<string, string> Of(Resource resource) =>
        (resource is IProcess ? Values.Processes : Values.Resources)?.GetValueOrDefault(resource.Key) ?? throw new KeyNotFoundException($"This fixture has no `{resource.Key}` of `{resource.App}`");
}

[JsonSourceGenerationOptions(JsonSerializerDefaults.Web)]
[JsonSerializable(typeof(FixtureReply))]
[JsonSerializable(typeof(JsonNode))]
[JsonSerializable(typeof(Lease))]
internal sealed partial class FixtureJson : JsonSerializerContext;

// --- [FIXTURES]

public sealed class FixtureException : EngineException
{
    internal FixtureException(FixtureRefusal refusal) : base(refusal.Data is { } detail ? $"{refusal.Message} ({detail})" : refusal.Message) =>
        (Code, Detail) = (refusal.Code, refusal.Data);

    public int Code { get; }

    public JsonElement? Detail { get; }
}

public class Fixture : IAsyncDisposable
{
    private readonly Engine.FixtureSession _session;

    private readonly Lease _lease;

    private readonly IReadOnlyList<Resource> _resources;

    private Task? _release;

    internal Fixture(Engine.FixtureSession session, Lease lease, IReadOnlyList<Resource> resources)
    {
        (_session, _lease, _resources) = (session, lease, resources);
        foreach (Resource resource in resources) lease.Of(resource);
    }

    public IReadOnlyDictionary<string, string> Variables => _lease.Values.Variables;

    public Task StopAsync<T>(Process<T> process, CancellationToken cancellationToken = default) => OperateAsync("stop", process, cancellationToken);

    public Task CrashAsync<T>(Process<T> process, CancellationToken cancellationToken = default) => OperateAsync("crash", process, cancellationToken);

    public Task StartAsync<T>(Process<T> process, CancellationToken cancellationToken = default) => OperateAsync("start", process, cancellationToken);

    public Task ReleaseAsync() => _release ??= _session.AskAsync("release", new() { ["handle"] = _lease.Handle });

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
        IReadOnlyDictionary<string, string> values = _lease.Of(resource);
        return resource.Read(name => values.GetValueOrDefault(name[(resource.Variable.Length + 1)..]));
    }

    private protected Task OperateAsync(string operation, Resource? resource, CancellationToken cancellationToken)
    {
        Resource target = resource ?? (_resources is [var only] ? only : throw new ArgumentNullException(nameof(resource), "Name the resource to act on, as this fixture has more than one"));
        JsonObject action = new() { [target is IProcess ? "process" : "resource"] = target.Key, ["operation"] = operation };
        return _session.AskAsync("perform", new() { ["handle"] = _lease.Handle, ["action"] = action }).WaitAsync(cancellationToken);
    }
}

public sealed class OwnFixture : Fixture
{
    internal OwnFixture(Engine.FixtureSession session, Lease lease, IReadOnlyList<Resource> resources) : base(session, lease, resources)
    {
    }

    public Task StopAsync(Resource? resource = null, CancellationToken cancellationToken = default) => OperateAsync("stop", resource, cancellationToken);

    public Task CrashAsync(Resource? resource = null, CancellationToken cancellationToken = default) => OperateAsync("crash", resource, cancellationToken);

    public Task StartAsync(Resource? resource = null, CancellationToken cancellationToken = default) => OperateAsync("start", resource, cancellationToken);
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
        public Resource<QueueConnection> Queue => Join(resource, QueueConnection.Read);
    }

    extension(Resource<QueueReceiverConnection> resource)
    {
        public Resource<QueueConnection> Queue => Join(resource, QueueConnection.Read);
    }

    extension<TMessage>(Resource<QueueSenderConnection<TMessage>> resource)
    {
        public Resource<QueueConnection<TMessage>> Queue => Join(resource, (variables, name) => new QueueConnection<TMessage>(QueueConnection.Read(variables, name), resource.Find(new(static _ => null)).Message));
    }

    extension<TMessage>(Resource<QueueReceiverConnection<TMessage>> resource)
    {
        public Resource<QueueConnection<TMessage>> Queue => Join(resource, (variables, name) => new QueueConnection<TMessage>(QueueConnection.Read(variables, name), resource.Find(new(static _ => null)).Message));
    }

    private static Resource<T> Join<T>(Resource side, Func<Variables, string, T> find) => new(side.App, side.Key, side.Variable, find, side.Request, side.Local);
}

public sealed partial class Engine
{
    private static readonly Dictionary<(string Executable, string Directory, string Environment), FixtureSession> Sessions = [];

    public Task<Fixture> FixtureAsync(IReadOnlyList<Resource> resources, CancellationToken cancellationToken = default) =>
        LeaseAsync("shared", Describe(resources), (session, lease) => new Fixture(session, lease, resources), cancellationToken);

    public Task<Fixture> FixtureAsync(BackendApp app, CancellationToken cancellationToken = default) =>
        LeaseAsync("shared", new() { ["app"] = app.Name }, static (session, lease) => new Fixture(session, lease, []), cancellationToken);

    public Task<OwnFixture> OwnFixtureAsync(IReadOnlyList<Resource> resources, CancellationToken cancellationToken = default) =>
        LeaseAsync("own", Describe(resources), (session, lease) => new OwnFixture(session, lease, resources), cancellationToken);

    public Task<OwnFixture> OwnFixtureAsync(BackendApp app, CancellationToken cancellationToken = default) =>
        LeaseAsync("own", new() { ["app"] = app.Name }, static (session, lease) => new OwnFixture(session, lease, []), cancellationToken);

    private async Task<TFixture> LeaseAsync<TFixture>(string instance, JsonObject request, Func<FixtureSession, Lease, TFixture> create, CancellationToken cancellationToken)
        where TFixture : Fixture
    {
        cancellationToken.ThrowIfCancellationRequested();
        request["instance"] = instance;
        FixtureSession session = Connect();
        Task<JsonElement> acquiring = session.AskAsync("acquire", request);
        try
        {
            JsonElement lease = await acquiring.WaitAsync(cancellationToken).ConfigureAwait(false);
            return create(session, lease.Deserialize(FixtureJson.Default.Lease)!);
        }
        catch
        {
            _ = ReleaseAsync();
            throw;
        }

        async Task ReleaseAsync()
        {
            await ((Task)acquiring).ConfigureAwait(ConfigureAwaitOptions.SuppressThrowing);
            if (!acquiring.IsCompletedSuccessfully) return;
            JsonObject handle = new() { ["handle"] = JsonValue.Create(acquiring.Result.GetProperty("handle")) };
            await ((Task)session.AskAsync("release", handle)).ConfigureAwait(ConfigureAwaitOptions.SuppressThrowing);
        }
    }

    private static JsonObject Describe(IReadOnlyList<Resource> resources) => new() { ["resources"] = new JsonArray([.. resources.Select(DescribeEntry)]) };

    private static JsonObject DescribeEntry(Resource resource)
    {
        string request = resource.Request ?? throw new ArgumentException($"{resource.Variable} has no server that a fixture could start. Lease `Resources.App` to run a process", nameof(resource));
        JsonObject entry = new() { ["key"] = resource.Key, ["request"] = JsonNode.Parse(request) };
        if (resource.Local is { } local) entry["local"] = JsonNode.Parse(local);
        return entry;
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
        private readonly Channel<JsonNode> _requests = Channel.CreateUnbounded<JsonNode>();

        private readonly ConcurrentDictionary<int, TaskCompletionSource<JsonElement>> _replies = [];

        private int _last;

        private readonly Task<EngineException> _ended;

        internal FixtureSession(Process engine) => _ended = ServeAsync(engine);

        internal bool IsOpen { get; private set; } = true;

        internal async Task<JsonElement> AskAsync(string method, JsonObject parameters)
        {
            int id = Interlocked.Increment(ref _last);
            TaskCompletionSource<JsonElement> reply = _replies[id] = new(TaskCreationOptions.RunContinuationsAsynchronously);
            if (!_requests.Writer.TryWrite(new JsonObject { ["jsonrpc"] = "2.0", ["id"] = id, ["method"] = method, ["params"] = parameters })) throw await _ended.ConfigureAwait(false);
            return await reply.Task.ConfigureAwait(false);
        }

        private async Task<EngineException> ServeAsync(Process engine)
        {
            PipeReader output = PipeReader.Create(engine.StandardOutput.BaseStream, new(leaveOpen: true));
            Task sending = SendAsync(engine.StandardInput.BaseStream, _requests.Reader, FixtureJson.Default.JsonNode);
            EngineException? unreadable = await AnswerAsync(output).ConfigureAwait(false);
            IsOpen = false;
            _requests.Writer.Complete();
            await sending.ConfigureAwait(ConfigureAwaitOptions.SuppressThrowing);
            await output.CompleteAsync().ConfigureAwait(false);
            ProcessExitStatus status = await EndAsync(engine).ConfigureAwait(false);
            EngineException cause = unreadable ?? new($"The engine ended with {status} before it answered. It wrote the cause to standard error");
            foreach (TaskCompletionSource<JsonElement> reply in _replies.Values) reply.TrySetException(cause);
            return cause;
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
