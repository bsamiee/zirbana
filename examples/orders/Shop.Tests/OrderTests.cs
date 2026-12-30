using Npgsql;
using Xunit;
using Zirbana;
using Zirbana.ShopApp;

namespace Shop.Tests;

// --- [TESTS] ---------------------------------------------------------------------------

public sealed class OrderTests
{
    private static readonly Engine Engine = new();

    [Fact(Timeout = 120_000)]
    public async Task AnOrderGetsTheReceiptOfItsJob()
    {
        CancellationToken cancelled = TestContext.Current.CancellationToken;
        await using Fixture shop = await Engine.FixtureAsync([Resources.Db, Resources.Receipts], cancelled);
        await using NpgsqlDataSource source = NpgsqlDataSource.Create((string)shop[Resources.Db].PoolConnectionString);
        using Receipts worker = new(source, Engine, shop[Resources.Receipts]);
        Orders orders = new(source, shop[Resources.Receipts]);

        await worker.StartAsync(cancelled);
        Guid job = await orders.PlaceAsync("a-1", 1999, cancelled);
        Guid? receipt = null;
        while (receipt is null)
        {
            await await Task.WhenAny(worker.ExecuteTask!, Task.Delay(50, cancelled));
            receipt = await orders.FindReceiptAsync("a-1", cancelled);
        }

        await worker.StopAsync(cancelled);
        Assert.Equal(job, receipt);
    }
}
