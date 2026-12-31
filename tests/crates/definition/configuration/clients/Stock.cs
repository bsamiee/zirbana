using Grpc.Core;
using Grpc.Net.Client;
using Stock.V1;
using Zirbana;
using Zirbana.ShopApp;

// --- [TESTS] ---------------------------------------------------------------------------

internal static class StockCalls
{
    public static async Task RunAsync()
    {
        ProcessConnection leased = new(Host: "localhost", Port: 443, Url: Variable("STOCK_SECURE_URL"), Tls: true, Authority: Variable("AUTHORITY"));
        foreach (ProcessConnection connection in new[] { Resources.Stock.Read(), leased })
        {
            using GrpcChannel channel = connection.CreateChannel();
            Stock.V1.Stock.StockClient stock = new(channel);
            Item pen = await stock.GetAsync(new() { Id = "pen" });
            List<long> counts = [];
            using AsyncServerStreamingCall<Item> watching = stock.Watch(new() { Id = "pen" });
            await foreach (Item item in watching.ResponseStream.ReadAllAsync())
            {
                counts.Add(item.Count);
                if (counts.Count is 3) break;
            }

            StatusCode refused = await RefusalAsync(stock.GetAsync(new() { Id = "none" }));
            if ((pen.Count, refused, counts) is not (9007199254740993, StatusCode.NotFound, [0, 1, 2])) throw new InvalidOperationException($"{pen}, {refused}, {string.Join(", ", counts)}");
        }

        using GrpcChannel untrusted = (leased with { Authority = null }).CreateChannel();
        if (await RefusalAsync(new Stock.V1.Stock.StockClient(untrusted).GetAsync(new() { Id = "pen" })) is StatusCode.OK) throw new InvalidOperationException("The server was trusted");
    }

    private static string Variable(string name) => Environment.GetEnvironmentVariable(name) ?? throw new InvalidOperationException(name);

    private static async Task<StatusCode> RefusalAsync(AsyncUnaryCall<Item> call)
    {
        try
        {
            await call;
            return StatusCode.OK;
        }
        catch (RpcException refusal)
        {
            return refusal.StatusCode;
        }
    }
}
