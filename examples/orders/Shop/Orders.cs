using Messaging;
using Npgsql;
using Zirbana;
using Zirbana.ShopApp;

namespace Shop;

// --- [TYPES] ---------------------------------------------------------------------------

public sealed class Orders(NpgsqlDataSource source, IJobSender<ReceiptsMessage> receipts)
{
    public async Task<Guid> PlaceAsync(string id, long cents, CancellationToken cancellationToken = default)
    {
        await using NpgsqlConnection connection = await source.OpenConnectionAsync(cancellationToken);
        await using NpgsqlTransaction transaction = await connection.BeginTransactionAsync(cancellationToken);
        await using NpgsqlCommand insert = new("INSERT INTO orders (id, cents) VALUES ($1, $2)", connection, transaction) { Parameters = { new() { Value = id }, new() { Value = cents } } };
        await insert.ExecuteNonQueryAsync(cancellationToken);
        Guid job = await receipts.SendOnceAsync(transaction, id, new() { Order = id, Cents = cents }, TimeSpan.FromDays(1), cancellationToken);
        await transaction.CommitAsync(cancellationToken);
        return job;
    }

    public async Task<Guid?> FindReceiptAsync(string id, CancellationToken cancellationToken = default)
    {
        await using NpgsqlCommand select = source.CreateCommand("SELECT receipt FROM orders WHERE id = $1");
        select.Parameters.Add(new() { Value = id });
        return await select.ExecuteScalarAsync(cancellationToken) as Guid?;
    }
}

public sealed class Receipts(NpgsqlDataSource source, Engine engine, IJobReceiver<ReceiptsMessage> receipts) : BackgroundService
{
    protected override Task ExecuteAsync(CancellationToken stoppingToken) =>
        engine.WorkAsync(receipts, ReceiveAsync, new() { Slots = 10, Timeout = TimeSpan.FromSeconds(30) }, stoppingToken);

    private async Task ReceiveAsync(Job<ReceiptsMessage> job, CancellationToken cancellationToken)
    {
        await using NpgsqlConnection connection = await source.OpenConnectionAsync(cancellationToken);
        await job.CompleteInTransactionAsync(connection, async transaction =>
        {
            await using NpgsqlCommand update = new("UPDATE orders SET receipt = $2 WHERE id = $1", connection, (NpgsqlTransaction)transaction) { Parameters = { new() { Value = job.Payload.Order }, new() { Value = Guid.Parse(job.Id) } } };
            await update.ExecuteNonQueryAsync(cancellationToken);
        });
    }
}
