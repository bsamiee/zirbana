using Npgsql;
using Shop;
using Zirbana;
using Zirbana.ShopApp;

// --- [OPERATIONS] ----------------------------------------------------------------------

static IServiceCollection AddResources(IServiceCollection services) => services
    .AddSingleton(NpgsqlDataSource.Create((string)Resources.Db.Read().PoolConnectionString))
    .AddSingleton<IJobSender<ReceiptsMessage>>(Resources.Receipts.Read())
    .AddSingleton<IJobReceiver<ReceiptsMessage>>(Resources.Receipts.Read());

static IHost Work()
{
    HostApplicationBuilder builder = Host.CreateApplicationBuilder();
    AddResources(builder.Services).AddSingleton<Engine>().AddHostedService<Receipts>();
    return builder.Build();
}

static IHost Serve()
{
    WebApplicationBuilder builder = WebApplication.CreateSlimBuilder();
    AddResources(builder.Services).AddSingleton<Orders>();
    WebApplication app = builder.Build();
    app.MapGet("/", () => "orders");
    app.MapPost("/orders/{id}", (string id, long cents, Orders orders, CancellationToken cancelled) => orders.PlaceAsync(id, cents, cancelled));
    app.MapGet("/orders/{id}/receipt", (string id, Orders orders, CancellationToken cancelled) => orders.FindReceiptAsync(id, cancelled));
    return app;
}

// --- [COMPOSITION] ---------------------------------------------------------------------

await (args is ["work"] ? Work() : Serve()).RunAsync();
