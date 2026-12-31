using System.Collections.Concurrent;
using System.Globalization;
using System.Runtime.CompilerServices;
using System.Text.Json;
using System.Text.Json.Serialization;
using Npgsql;

namespace Zirbana;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [POSITIONS]

public readonly record struct InitialPosition
{
    private InitialPosition(bool isEnd, long? position) => (IsEnd, Position) = (isEnd, position);

    public static InitialPosition Start => default;

    public static InitialPosition End { get; } = new(true, null);

    internal bool IsEnd { get; }

    internal long? Position { get; }

    public static InitialPosition At(long position)
    {
        ArgumentOutOfRangeException.ThrowIfNegative(position);
        return new(false, position);
    }

    public override string ToString() => Position?.ToString(CultureInfo.InvariantCulture) ?? (IsEnd ? "end" : "start");
}

// --- [ITEMS]

public abstract record StreamItem<TMessage>
{
    private StreamItem(string cursor) => Cursor = cursor;

    public string Cursor { get; }

    public sealed record Record : StreamItem<TMessage>
    {
        private readonly Lazy<StrongBox<TMessage>> _payload;

        internal Record(StreamEntry entry, JsonSerializerOptions? json) : base(entry.Cursor) =>
            (Position, Id, Key, Sent, Headers, _payload) = (entry.Position, entry.Id, entry.Key, entry.Sent, entry.Headers, new Lazy<StrongBox<TMessage>>(() => new(Payloads.Read<TMessage>(entry.Payload, json))));

        public long Position { get; }

        public string Id { get; }

        public string? Key { get; }

        public DateTimeOffset Sent { get; }

        public IReadOnlyDictionary<string, string> Headers { get; }

        public TMessage Payload => _payload.Value.Value!;

        public override string ToString() => $"{Id} at {Position}";
    }

    public sealed record Gap(string Cursor, long? Lost) : StreamItem<TMessage>(Cursor);

    public sealed record Keepalive(string Cursor) : StreamItem<TMessage>(Cursor);
}

// --- [ANSWERS]

internal sealed record StreamEntry(string Cursor, long Position, string Id, string? Key, DateTimeOffset Sent, IReadOnlyDictionary<string, string> Headers, JsonElement Payload);

internal sealed record StreamLoss(long? Lost, string Resume);

internal sealed record StreamAnswer(IReadOnlyList<StreamEntry>? Records = null, StreamLoss? Gap = null)
{
    internal IReadOnlyList<StreamItem<TMessage>> Items<TMessage>(JsonSerializerOptions? json) => this switch
    {
        { Gap: { } gap } => [new StreamItem<TMessage>.Gap(gap.Resume, gap.Lost)],
        { Records: { } records } => [.. records.Select(entry => new StreamItem<TMessage>.Record(entry, json))],
        _ => throw new JsonException("The database answered a read of a stream with neither records nor a gap"),
    };
}

[JsonSourceGenerationOptions(PropertyNamingPolicy = JsonKnownNamingPolicy.CamelCase, MaxDepth = int.MaxValue)]
[JsonSerializable(typeof(StreamAnswer))]
internal sealed partial class StreamJson : JsonSerializerContext;

// --- [SESSIONS]

internal readonly record struct StreamSource(string Name, Secret ConnectionString, Secret PoolConnectionString)
{
    internal Task<string> SelectCursorAsync(InitialPosition from, CancellationToken cancellationToken) =>
        ScalarQuery.SelectAsync<string>(PoolConnectionString, "SELECT jobs.stream_cursor($1, $2)", [Name, from.ToString()], cancellationToken);

    internal async Task<StreamAnswer> SelectRecordsAsync(string cursor, CancellationToken cancellationToken)
    {
        string answer = await ScalarQuery.SelectAsync<string>(PoolConnectionString, "SELECT jobs.records($1, $2)::text", [Name, cursor], cancellationToken).ConfigureAwait(false);
        return JsonSerializer.Deserialize(answer, StreamJson.Default.StreamAnswer)!;
    }
}

internal sealed class StreamSession : IAsyncDisposable
{
    private static readonly Dictionary<StreamSource, StreamSession> Sessions = [];

    private readonly ConcurrentDictionary<(Task Heard, string Cursor), Lazy<Task<StreamAnswer>>> _reads = new();

    private readonly TaskCompletionSource _opened = new(TaskCreationOptions.RunContinuationsAsynchronously);

    private readonly CancellationTokenSource _closing = new();

    private readonly StreamSource _source;

    private readonly Task _listening;

    private TaskCompletionSource _heard = new(TaskCreationOptions.RunContinuationsAsynchronously);

    private int _readers;

    private StreamSession(StreamSource source)
    {
        _source = source;
        _listening = Task.Run(ListenAsync);
    }

    internal Task Opened => _opened.Task;

    internal Task Heard => Volatile.Read(ref _heard).Task;

    internal static StreamSession Join(StreamSource source)
    {
        lock (Sessions)
        {
            StreamSession session = Sessions.GetValueOrDefault(source) ?? (Sessions[source] = new(source));
            session._readers++;
            return session;
        }
    }

    internal Task<StreamAnswer> ReadAsync(Task heard, string cursor) => _reads.GetOrAdd((heard, cursor), key => new(() => ReadOnceAsync(key))).Value;

    public async ValueTask DisposeAsync()
    {
        lock (Sessions)
        {
            if (--_readers > 0) return;
            Leave();
        }

        await _closing.CancelAsync().ConfigureAwait(false);
        await _listening.ConfigureAwait(false);
    }

    private async Task<StreamAnswer> ReadOnceAsync((Task Heard, string Cursor) read)
    {
        try
        {
            return await _source.SelectRecordsAsync(read.Cursor, _closing.Token).ConfigureAwait(false);
        }
        finally
        {
            _reads.TryRemove(read, out _);
        }
    }

    private async Task ListenAsync()
    {
        try
        {
            NpgsqlConnectionStringBuilder direct = new((string)_source.ConnectionString) { Pooling = false, KeepAlive = (int)Streams.Silence.TotalSeconds };
            await using NpgsqlConnection connection = new(direct.ConnectionString);
            await connection.OpenAsync(_closing.Token).ConfigureAwait(false);
            string channel = await ScalarQuery.SelectAsync<string>(connection, null, "SELECT jobs.channel($1)", [_source.Name], _closing.Token).ConfigureAwait(false);
            await using (NpgsqlCommand listen = new($"LISTEN \"{channel}\"", connection)) await listen.ExecuteNonQueryAsync(_closing.Token).ConfigureAwait(false);
            _opened.SetResult();
            while (true)
            {
                await connection.WaitAsync(_closing.Token).ConfigureAwait(false);
                Interlocked.Exchange(ref _heard, new(TaskCreationOptions.RunContinuationsAsynchronously)).SetResult();
            }
        }
        catch (OperationCanceledException) when (_closing.IsCancellationRequested)
        {
        }
        catch (Exception lost)
        {
            lock (Sessions) Leave();
            if (!_opened.TrySetException(lost)) Volatile.Read(ref _heard).TrySetException(lost);
        }
    }

    private void Leave()
    {
        if (Sessions.GetValueOrDefault(_source) == this) Sessions.Remove(_source);
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

public static class Streams
{
    internal static readonly TimeSpan Silence = TimeSpan.FromSeconds(15);

    extension<TMessage>(IStreamSubscriber<TMessage> stream)
    {
        private StreamSource Source => new(stream.Stored, stream.ConnectionString, stream.PoolConnectionString);

        public Task<string> ReadCursorAsync(InitialPosition? from = null, CancellationToken cancellationToken = default) => stream.Source.SelectCursorAsync(from ?? InitialPosition.End, cancellationToken);

        public IAsyncEnumerable<StreamItem<TMessage>> ReadRecordsAsync(
            string? after = null, InitialPosition? from = null, TimeSpan? keepalive = null, JsonSerializerOptions? json = null, CancellationToken stopping = default, CancellationToken cancellationToken = default)
        {
            TimeSpan silence = keepalive ?? Silence;
            ArgumentOutOfRangeException.ThrowIfLessThanOrEqual(silence, TimeSpan.Zero, nameof(keepalive));
            return EndAtAsync(FollowAsync<TMessage>(stream.Source, after, from ?? InitialPosition.End, silence, json), stopping, cancellationToken);
        }
    }

    private static async IAsyncEnumerable<StreamItem<TMessage>> FollowAsync<TMessage>(
        StreamSource source, string? after, InitialPosition from, TimeSpan keepalive, JsonSerializerOptions? json, [EnumeratorCancellation] CancellationToken cancellationToken = default)
    {
        await using StreamSession session = StreamSession.Join(source);
        await session.Opened.WaitAsync(cancellationToken).ConfigureAwait(false);
        string cursor = string.IsNullOrEmpty(after) ? await source.SelectCursorAsync(from, cancellationToken).ConfigureAwait(false) : after;
        for (long due = 0; ;)
        {
            Task heard = session.Heard;
            StreamAnswer answer = await session.ReadAsync(heard, cursor).WaitAsync(cancellationToken).ConfigureAwait(false);
            IReadOnlyList<StreamItem<TMessage>> read = answer.Items<TMessage>(json);
            IReadOnlyList<StreamItem<TMessage>> items = read is [] && Environment.TickCount64 >= due ? [new StreamItem<TMessage>.Keepalive(cursor)] : read;
            foreach (StreamItem<TMessage> item in items)
            {
                cursor = item.Cursor;
                yield return item;
            }

            if (items is [_, ..]) due = Environment.TickCount64 + (long)Math.Ceiling(keepalive.TotalMilliseconds);
            if (read is [_, ..]) continue;
            await heard.WaitAsync(TimeSpan.FromMilliseconds(Math.Clamp(due - Environment.TickCount64, 0, int.MaxValue)), cancellationToken).ConfigureAwait(ConfigureAwaitOptions.SuppressThrowing);
            cancellationToken.ThrowIfCancellationRequested();
            if (heard.IsCompleted) await heard.ConfigureAwait(false);
        }
    }

    private static async IAsyncEnumerable<TItem> EndAtAsync<TItem>(IAsyncEnumerable<TItem> items, CancellationToken stopping, [EnumeratorCancellation] CancellationToken cancellationToken)
    {
        using CancellationTokenSource ending = CancellationTokenSource.CreateLinkedTokenSource(stopping, cancellationToken);
        await using IAsyncEnumerator<TItem> reader = items.GetAsyncEnumerator(ending.Token);
        while (!stopping.IsCancellationRequested && await MoveAsync().ConfigureAwait(false)) yield return reader.Current;

        async Task<bool> MoveAsync()
        {
            try
            {
                return await reader.MoveNextAsync().ConfigureAwait(false);
            }
            catch (OperationCanceledException) when (ending.IsCancellationRequested)
            {
                cancellationToken.ThrowIfCancellationRequested();
                return false;
            }
        }
    }
}
