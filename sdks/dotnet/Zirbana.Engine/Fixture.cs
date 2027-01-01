using System.Text.Json;
using System.Text.Json.Serialization;

namespace Zirbana;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [REQUESTS]

internal sealed record FixtureRequest<TParameters>(string Method, TParameters Params)
{
    public string Jsonrpc => "2.0";

    public int Id => 1;
}

internal sealed record FixtureAcquisition(string? App, IReadOnlyList<RequestedResource>? Resources, string Instance);

internal sealed record RequestedResource(string Key, JsonElement Request, JsonElement? Local = null);

internal sealed record LeaseCommand(long Handle, IReadOnlyDictionary<string, string>? Action = null);

// --- [REPLIES]

internal sealed record FixtureReply(JsonElement Result = default, FixtureRefusal? Error = null);

internal sealed record FixtureRefusal(int Code, string Message, RefusalData Data = default);

internal union RefusalData(string, RefusalClass);

internal sealed record RefusalClass(Operations.FailureClass Class);

internal sealed record Lease(long Handle, LeasedValues Values);

internal sealed record LeasedValues(
    IReadOnlyDictionary<string, IReadOnlyDictionary<string, string>> Resources,
    IReadOnlyDictionary<string, IReadOnlyDictionary<string, string>> Processes,
    IReadOnlyDictionary<string, string> Variables);

[JsonSourceGenerationOptions(JsonSerializerDefaults.Web, DefaultIgnoreCondition = JsonIgnoreCondition.WhenWritingNull)]
[JsonSerializable(typeof(FixtureRequest<FixtureAcquisition>))]
[JsonSerializable(typeof(FixtureRequest<LeaseCommand>))]
[JsonSerializable(typeof(FixtureReply))]
[JsonSerializable(typeof(Lease))]
internal sealed partial class FixtureJson : JsonSerializerContext;

// --- [LEASES]

internal sealed class FixtureLease(Exchange engine, Lease lease, string? app, IReadOnlyList<Resource> resources)
{
    private readonly SemaphoreSlim _turn = new(1);

    private Task? _release;

    internal IReadOnlyDictionary<string, string> Variables => lease.Values.Variables;

    internal static async Task<JsonElement> AskAsync<TParameters>(Exchange engine, string method, TParameters parameters)
    {
        await engine.WriteAsync(JsonSerializer.Serialize(new FixtureRequest<TParameters>(method, parameters), FixtureJson.Default.Options.GetTypeInfo<FixtureRequest<TParameters>>())).ConfigureAwait(false);
        string answer = await engine.ReadAsync().ConfigureAwait(false) ?? throw new EngineException("The engine of this fixture", await engine.WaitAsync().ConfigureAwait(false));
        FixtureReply reply = engine.Decode(answer, FixtureJson.Default.FixtureReply);
        return reply.Error is { } refusal ? throw new FixtureException(refusal) : reply.Result;
    }

    internal IReadOnlyDictionary<string, string> Find(Resource resource)
    {
        bool isHeld = resource.App == app || resources.Any(held => (held.App, held.Key) == (resource.App, resource.Key));
        return (isHeld ? (resource is IProcess ? lease.Values.Processes : lease.Values.Resources).GetValueOrDefault(resource.Key) : null)
            ?? throw new KeyNotFoundException($"This fixture has no `{resource.Key}` of `{resource.App}`");
    }

    internal Task PerformAsync(string operation, Resource? resource, CancellationToken cancellationToken)
    {
        Resource target = resource ?? (resources is [var only] ? only : throw new ArgumentNullException(nameof(resource), "Name the resource to act on, as this fixture has more than one"));
        Find(target);
        Dictionary<string, string> action = new() { [target is IProcess ? "process" : "resource"] = target.Key, ["operation"] = operation };
        return CommandAsync("perform", action).WaitAsync(cancellationToken);
    }

    internal Task ReleaseAsync() => _release ??= GiveBackAsync();

    private async Task GiveBackAsync()
    {
        try
        {
            await CommandAsync("release").ConfigureAwait(false);
        }
        finally
        {
            await engine.EndAsync(Task.CompletedTask).ConfigureAwait(false);
        }
    }

    private async Task CommandAsync(string method, IReadOnlyDictionary<string, string>? action = null)
    {
        await _turn.WaitAsync(CancellationToken.None).ConfigureAwait(false);
        try
        {
            await AskAsync(engine, method, new LeaseCommand(lease.Handle, action)).ConfigureAwait(false);
        }
        finally
        {
            _turn.Release();
        }
    }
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
    internal Fixture(FixtureLease lease) => Lease = lease;

    private protected FixtureLease Lease { get; }

    public IReadOnlyDictionary<string, string> Variables => Lease.Variables;

    public Task StopAsync<T>(Process<T> process, CancellationToken cancellationToken = default) => Lease.PerformAsync("stop", process, cancellationToken);

    public Task CrashAsync<T>(Process<T> process, CancellationToken cancellationToken = default) => Lease.PerformAsync("crash", process, cancellationToken);

    public Task StartAsync<T>(Process<T> process, CancellationToken cancellationToken = default) => Lease.PerformAsync("start", process, cancellationToken);

    public Task ReleaseAsync() => Lease.ReleaseAsync();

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
        IReadOnlyDictionary<string, string> values = Lease.Find(resource);
        return resource.Read(name => values.GetValueOrDefault(name[(resource.Variable.Length + 1)..]));
    }
}

public sealed class OwnFixture : Fixture
{
    internal OwnFixture(FixtureLease lease) : base(lease)
    {
    }

    public Task StopAsync(Resource? resource = null, CancellationToken cancellationToken = default) => Lease.PerformAsync("stop", resource, cancellationToken);

    public Task CrashAsync(Resource? resource = null, CancellationToken cancellationToken = default) => Lease.PerformAsync("crash", resource, cancellationToken);

    public Task StartAsync(Resource? resource = null, CancellationToken cancellationToken = default) => Lease.PerformAsync("start", resource, cancellationToken);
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
    public async Task<Fixture> FixtureAsync(IReadOnlyList<Resource> resources, CancellationToken cancellationToken = default) =>
        new(await LeaseAsync(null, resources, "shared", cancellationToken).ConfigureAwait(false));

    public async Task<Fixture> FixtureAsync(BackendApp app, CancellationToken cancellationToken = default) => new(await LeaseAsync(app.Name, [], "shared", cancellationToken).ConfigureAwait(false));

    public async Task<OwnFixture> OwnFixtureAsync(IReadOnlyList<Resource> resources, CancellationToken cancellationToken = default) =>
        new(await LeaseAsync(null, resources, "own", cancellationToken).ConfigureAwait(false));

    public async Task<OwnFixture> OwnFixtureAsync(BackendApp app, CancellationToken cancellationToken = default) => new(await LeaseAsync(app.Name, [], "own", cancellationToken).ConfigureAwait(false));

    private async Task<FixtureLease> LeaseAsync(string? app, IReadOnlyList<Resource> resources, string instance, CancellationToken cancellationToken)
    {
        cancellationToken.ThrowIfCancellationRequested();
        FixtureAcquisition request = new(app, app is null ? [.. resources.Select(Request)] : null, instance);
        Exchange engine = Attach("hold");
        Task<JsonElement> acquiring = FixtureLease.AskAsync(engine, "acquire", request);
        try
        {
            JsonElement leased = await acquiring.WaitAsync(cancellationToken).ConfigureAwait(false);
            return new(engine, leased.Deserialize(FixtureJson.Default.Lease)!, app, resources);
        }
        catch
        {
            engine.Close();
            _ = engine.EndAsync(acquiring);
            throw;
        }

        static RequestedResource Request(Resource resource) => new(
            resource.Key,
            JsonElement.Parse(resource.Request ?? throw new ArgumentException($"{resource.Variable} has no server that a fixture could start. Lease `Resources.App` to run a process", nameof(resources))),
            resource.Local is { } local ? JsonElement.Parse(local) : null);
    }
}
