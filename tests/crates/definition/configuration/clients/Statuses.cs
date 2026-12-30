using System.Net;
using System.Net.ServerSentEvents;
using System.Text.Json;
using Zirbana;
using Zirbana.ShopApp.StatusesApi;

// --- [TESTS] ---------------------------------------------------------------------------

internal static class StatusCalls
{
    public static async Task RunAsync()
    {
        const string Json = "application/json";
        const string Changes = "event: change\ndata: {\"added\":1}\n\nevent: change\ndata: {\"removed\":2}\n\nevent: later\ndata: 3\n\ndata: 4\n\n";
        StatusesClient statuses = new(new HttpClient(new Gateway(
            (HttpStatusCode.Created, Json, "{\"id\":\"a\"}"),
            (HttpStatusCode.Accepted, Json, "{\"receipt\":\"b\"}"),
            (HttpStatusCode.Conflict, Json, "{\"holder\":\"c\"}"),
            (HttpStatusCode.InternalServerError, Json, "{\"until\":\"d\"}"),
            (HttpStatusCode.ServiceUnavailable, "text/plain", "later"),
            (HttpStatusCode.NotFound, Json, "{\"title\":\"e\"}"),
            (HttpStatusCode.Found, null, ""),
            (HttpStatusCode.BadGateway, Json, ""),
            (HttpStatusCode.OK, "text/event-stream", Changes))) { BaseAddress = new("http://localhost") });

        // --- [ANSWERS]

        List<string> answers = [];
        for (int call = 0; call < 6; call++) answers.Add(await PlaceAsync(statuses));
        Expect.Equal("201 a, 202 b, 409 c, 500 d, 503, 404 e", string.Join(", ", answers));
        foreach (HttpStatusCode status in new[] { HttpStatusCode.Found, HttpStatusCode.BadGateway })
        {
            UndocumentedAnswerException other = await Expect.FailureAsync<UndocumentedAnswerException>(() => PlaceAsync(statuses));
            Expect.Equal<(HttpStatusCode?, bool)>((status, true), (other.StatusCode, other.InnerException is JsonException));
        }

        // --- [EVENTS]

        string[] changes = await statuses.WatchChangesAsync().Select(static change => change.Data switch
        {
            WatchChangesEvent.Change(WatchChangesChangeAdded { Added: var added }) => $"+{added}",
            WatchChangesEvent.Change(WatchChangesChangeRemoved { Removed: var removed }) => $"-{removed}",
            WatchChangesEvent.Default(var name, var data) => $"{name} {data}",
            _ => "",
        }).ToArrayAsync();
        Expect.Equal("+1, -2, later 3, message 4", string.Join(", ", changes));
    }

    private static async Task<string> PlaceAsync(StatusesClient statuses)
    {
        try
        {
            return await statuses.PlaceOrderAsync(1, x1: "one", x12: "two") switch
            {
                PlaceOrderResult.Created { Body.Id: var id } => $"201 {id}",
                PlaceOrderResult.Status2xx { Status: var status, Body.Receipt: var receipt } => $"{(int)status} {receipt}",
                _ => "",
            };
        }
        catch (ApiException<PlaceOrderFailure> refused)
        {
            return refused.Failure switch
            {
                PlaceOrderFailure.Conflict { Body.Holder: var holder } => $"409 {holder}",
                PlaceOrderFailure.ServiceUnavailable => "503",
                PlaceOrderFailure.ServerError { Status: var status, Body.Until: var until } => $"{(int)status} {until}",
                PlaceOrderFailure.Default { Status: var status, Body.Title: var title } => $"{(int)status} {title}",
                _ => "",
            };
        }
    }
}
