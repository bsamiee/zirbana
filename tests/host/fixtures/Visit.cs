using System.Data.Common;
using System.Text.Json;
using Npgsql;
using Zirbana;

Engine engine = new() { Executable = args[0] };
await using Fixture api = await engine.FixtureAsync(Zirbana.ShopApp.Resources.App);
string url = api[Zirbana.ShopApp.Processes.Web].Url;
string? before = await VisitAsync();
await api.CrashAsync(Zirbana.ShopApp.Processes.OrderWorker);
await api.StartAsync(Zirbana.ShopApp.Processes.OrderWorker);
await api.CrashAsync(Zirbana.ShopApp.Processes.Web);
bool isDown = await VisitAsync() is null;
await api.StartAsync(Zirbana.ShopApp.Processes.Web);
string?[] pages = [before, await VisitAsync()];
object[] jobs = await Task.WhenAll(
    DeliverAsync(Zirbana.ShopApp.Resources.Db, Zirbana.ShopApp.Resources.Signed.Queue),
    DeliverAsync(Zirbana.ArchiveApp.Resources.Db, Zirbana.ArchiveApp.Resources.Signed.Queue));
Console.WriteLine(JsonSerializer.Serialize(new { pages, isDown, jobs }));

async Task<string?> VisitAsync()
{
    using HttpClient client = new();
    try
    {
        return (await client.GetStringAsync(url)).Trim();
    }
    catch (HttpRequestException)
    {
        return null;
    }
}

async Task<object> DeliverAsync(Resource<RelationalDatabaseConnection> database, Resource<QueueConnection> queue)
{
    await using Fixture leased = await engine.FixtureAsync([database, queue]);
    await using NpgsqlConnection connection = new((string)leased[database].PoolConnectionString);
    await connection.OpenAsync();
    async Task<int> AskAsync(string statement, DbTransaction? transaction = null)
    {
        await using DbCommand command = connection.CreateCommand();
        (command.CommandText, command.Transaction) = (statement, transaction);
        return Convert.ToInt32(await command.ExecuteScalarAsync());
    }

    await AskAsync("CREATE TABLE ledger (amount integer)");
    await leased[queue].SendAsync(connection, "indigo");
    List<string?> payloads = [];
    using CancellationTokenSource stop = new();
    await engine.WorkAsync(leased[queue], async (job, cancelled) =>
    {
        payloads.Add(job.Payload.GetString());
        int quote = await job.StepInTransactionAsync("quote", connection, transaction => AskAsync("INSERT INTO ledger VALUES (7) RETURNING amount", transaction));
        await job.CompleteInTransactionAsync(connection, transaction => AskAsync($"INSERT INTO ledger VALUES ({-quote})", transaction));
        await stop.CancelAsync();
    }, stopping: stop.Token);
    return new { payloads, posted = await AskAsync("SELECT count(*) FROM ledger WHERE abs(amount) = 7") };
}
