using System.Net;
using System.Net.ServerSentEvents;
using Zirbana;
using Zirbana.ShopApp.NamesApi;
using Task = System.Threading.Tasks.Task;

// --- [FIXTURES] ------------------------------------------------------------------------

internal sealed class TakenNames() : NamesClient(new HttpClient())
{
    public override Task ReplaceAsync(string id, Sequence? body = null, Action<HttpRequestMessage>? configure = null, CancellationToken cancellationToken = default) =>
        Task.FromException(new ApiException<ReplaceFailure>(new(HttpStatusCode.Conflict), new ReplaceFailure.Conflict()));
}

// --- [TESTS] ---------------------------------------------------------------------------

internal static class NameCalls
{
    public static async Task RunAsync()
    {
        await WriteAsync();
        await ReadAsync();
        await FollowAsync();
        await ReplaceAsync();
    }

    private static async Task WriteAsync()
    {
        Gateway gateway = new((HttpStatusCode.OK, "application/json", "[]"), (HttpStatusCode.Accepted, null, ""), (HttpStatusCode.OK, "application/json", "3"));
        NamesClient names = Open(gateway);
        Expect.Equal(0, (await names.ListAsync(clients: ["a,b", "c"], self: 1, @class: "x", filter: new() { States = ["e"] })).Count);
        Expect.Equal(("GET /api/clients?clients=a%2Cb,c&self=1&class=x&filter=%7B%22states%22%3A%5B%22e%22%5D%7D", "application/json"), (gateway.Exchanges[0].Request, gateway.Exchanges[0].Headers["Accept"]));

        ImportResult imported = await names.ImportAsync(new ImportBodyLayout.Array([1, 2]), photo: new(new MemoryStream("..."u8.ToArray()), "front.png"), tags: ["a", "b"]);
        Expect.Equal<ImportResult>(new ImportResult.Accepted(), imported);
        string boundary = gateway.Exchanges[1].Headers["Content-Type"].Split('"')[1];
        string[] parts =
        [
            "Content-Disposition: form-data; name=\"layout\"\r\nContent-Type: application/json\r\n\r\n[1,2]",
            "Content-Disposition: form-data; name=\"photo\"; filename=\"front.png\"\r\nContent-Type: application/octet-stream\r\n\r\n...",
            "Content-Disposition: form-data; name=\"tags\"\r\n\r\na",
            "Content-Disposition: form-data; name=\"tags\"\r\n\r\nb",
        ];
        Expect.Equal(string.Join('\n', parts), string.Join('\n', gateway.Exchanges[1].Body.Split($"--{boundary}")[1..^1].Select(static part => part.Trim('\r', '\n'))));

        Expect.Equal(3, await names.UploadAsync(new MemoryStream("one"u8.ToArray()), configure: static request =>
        {
            request.Headers.Accept.ParseAdd("text/plain");
            request.Content!.Headers.ContentType = new("image/png");
        }));
        Expect.Equal(("PUT /api/files", "text/plain", "image/png", "one", "9"), (gateway.Exchanges[2].Request, gateway.Exchanges[2].Headers["Accept"], gateway.Exchanges[2].Headers["Content-Type"], gateway.Exchanges[2].Body, gateway.Exchanges[2].Headers["X-App"]));
        Expect.Equal("taskId", (await Expect.FailureAsync<ArgumentException>(() => names.DropTaskAsync("."))).ParamName);
    }

    private static async Task ReadAsync()
    {
        const string Whole = """{"id":"a","options":{"depth":2},"place":[1,"b"],"marks":[3],"stream":{"url":"c","bytes":4}}""";
        string[] others = ["null", """{"id":null}""", """{"id":"a","place":[1]}""", """{"id":"a","place":7}""", """{"id":"a","marks":true}""", """{"id":"a","stream":{"bytes":"4"}}""", "{"];
        Gateway gateway = new([(HttpStatusCode.OK, "application/json", Whole), (HttpStatusCode.NoContent, null, ""), .. others.Select(static body => (HttpStatusCode.OK, (string?)null, body)), (HttpStatusCode.OK, "image/png", "...")]);
        NamesClient names = Open(gateway);
        Zirbana.ShopApp.NamesApi.Task task = await names.ReadTaskAsync("a b");
        Expect.Equal(true, task is { Id: "a", Options.Depth: 2, Place: (1, "b"), Marks: TaskMarks.Array2 { Value: [3] }, Stream: { Url: "c", Others: { Count: 1 } counts } } && counts["bytes"] is 4);
        await names.DropTaskAsync("a");
        Expect.Equal(("GET /api/tasks/a%20b", "DELETE /api/tasks/a"), (gateway.Exchanges[0].Request, gateway.Exchanges[1].Request));
        foreach (string body in others) Expect.Equal(body, (await Expect.FailureAsync<UndocumentedAnswerException>(() => names.ReadTaskAsync("a"))).BodyText);
        using StreamReader archive = new(await names.DownloadAsync());
        Expect.Equal("...", await archive.ReadToEndAsync());
    }

    private static async Task FollowAsync()
    {
        NamesClient names = Open(new((HttpStatusCode.OK, "text/event-stream", "event: any\ndata: {\"owner\":{\"name\":\"a\"}}\n\ndata: {\n\n"), (HttpStatusCode.OK, "text/event-stream", "event: end\ndata\n\nevent: later\ndata: a\ndata:  b\n\n")));
        List<string?> owners = [];
        UndocumentedAnswerException broken = await Expect.FailureAsync<UndocumentedAnswerException>(async () =>
        {
            await foreach (SseItem<Zone> zone in names.ClientsAsync("x")) owners.Add($"{zone.EventType} {zone.Data.Owner?.Name}");
        });
        Expect.Equal(("any a", "{"), (string.Join(", ", owners), broken.BodyText));
        WatchEvent[] events = await names.WatchAsync().Select(static change => change.Data).ToArrayAsync();
        Expect.Equal(true, events is [WatchEvent.End(""), WatchEvent.Unrecognized("later", "a\n b")]);
    }

    private static async Task ReplaceAsync()
    {
        Gateway gateway = new((HttpStatusCode.NoContent, null, ""), (HttpStatusCode.NoContent, null, ""), (HttpStatusCode.Conflict, "text/plain", "taken"), (HttpStatusCode.UnprocessableEntity, "application/json", "{}"), (HttpStatusCode.UnprocessableEntity, "text/html", "<p>"));
        NamesClient names = Open(gateway);
        await names.ReplaceAsync("7");
        await names.ReplaceAsync("7", new() { Name = "e", Zone = new() });
        Expect.Equal(("", false), (gateway.Exchanges[0].Body, gateway.Exchanges[0].Headers.ContainsKey("Content-Type")));
        Expect.Equal(("{\"name\":\"e\",\"zone\":{}}", "application/json", "application/problem+json"), (gateway.Exchanges[1].Body, gateway.Exchanges[1].Headers["Content-Type"], gateway.Exchanges[1].Headers["Accept"]));
        foreach (ReplaceFailure failure in new ReplaceFailure[] { new ReplaceFailure.Conflict(), new ReplaceFailure.ClientError(HttpStatusCode.UnprocessableEntity, new()) })
        {
            Expect.Equal(failure, (await Expect.FailureAsync<ApiException<ReplaceFailure>>(() => names.ReplaceAsync("7"))).Failure);
        }

        Expect.Equal("<p>", (await Expect.FailureAsync<UndocumentedAnswerException>(() => names.ReplaceAsync("7"))).BodyText);
        Expect.Equal<ReplaceFailure>(new ReplaceFailure.Conflict(), (await Expect.FailureAsync<ApiException<ReplaceFailure>>(static () => new TakenNames().ReplaceAsync("7"))).Failure);
    }

    private static NamesClient Open(Gateway gateway) => new(new HttpClient(gateway) { BaseAddress = new("http://localhost"), DefaultRequestHeaders = { { "Accept", "text/html" }, { "X-App", "9" } } });
}
