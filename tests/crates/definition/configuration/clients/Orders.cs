#pragma warning disable CS0612
using System.Net;
using System.Net.ServerSentEvents;
using System.Security.Authentication;
using System.Text;
using Zirbana;
using Zirbana.ShopApp;
using Zirbana.ShopApp.OrdersApi;

// --- [TESTS] ---------------------------------------------------------------------------

internal static class OrderCalls
{
    public static async Task RunAsync()
    {
        EndpointConnection leased = new(Host: "localhost", Port: 443, Url: Variable("ORDERS_SECURE_URL"), Tls: true, Authority: Variable("AUTHORITY"), PublicUrl: "");
        using HttpClient own = new(leased.CreateHandler()) { BaseAddress = new($"{leased.Url}/"), DefaultRequestHeaders = { Authorization = new("Bearer", "amber") } };
        using OrdersClient read = new();
        using OrdersClient trusted = new(leased);
        using OrdersClient injected = new(own);
        foreach (OrdersClient orders in new[] { read, trusted, injected })
        {

            // --- [CALLS]

            Order order = await orders.GetOrderAsync(9007199254740993, tag: ["a b", "c&d"], xTrace: 7, session: "a;b");
            Expect.Equal(new Order { Id = 9007199254740993, State = new OrderState.Open(), Note = $"GET /orders/9007199254740993?tag=a%20b&tag=c%26d 7 session=a%3Bb{(orders == injected ? " Bearer amber" : "")}" }, order);
            Order bare = await orders.GetOrderAsync(7, configure: static request => request.Headers.Authorization = new("Bearer", "topaz"));
            Expect.Equal("GET /orders/7 Bearer topaz", bare.Note);
            Expect.Equal(new OrderState.Unrecognized("refunded"), (await orders.GetOrderAsync(3)).State);
            Expect.Equal(9, (await orders.GetOrderAsync(9)).Id);

            CreateOrderResult created = await orders.CreateOrderAsync(new() { State = OrderInputState.Paid, Total = 9007199254740993 });
            Expect.Equal(new CreateOrderResult.Created(new() { Id = 7, State = new OrderState.Paid(), Total = 9007199254740993 }), created);
            CreateOrderResult queued = await orders.CreateOrderAsync(new() { State = OrderInputState.Paid, Total = 1 });
            Expect.Equal(new CreateOrderResult.Accepted(new() { Job2 = "j1" }), queued);
            await orders.CancelOrderAsync(7);
            Expect.Equal("GET /orders/7", (await orders.GetOrderAsync(7)).Note?.Replace(" Bearer amber", ""));

            MemoryStream[] images = [new("one"u8.ToArray()), new("two"u8.ToArray())];
            string arrived = await orders.AddPhotosAsync("a/b", [new(images[0], "one.png"), images[1]], caption: "Désert", size: new() { Width = 3 });
            Expect.Equal("a%2Fb\ncaption:DÃ©sert\nfiles:one.png:image/png:one\nfiles:files:image/png:two\nsize:application/json:{\"width\":3}", arrived);
            Expect.Equal("text/plain; charset=utf-8 DÃ©sert", await orders.WriteNoteAsync(7, "Désert"));
            Expect.Equal("application/json null", await orders.ChangeNoteAsync(7, null));
            Expect.Equal("application/json {\"text\":\"fragile\"}", await orders.LabelOrderAsync(body: 7, body2: new() { Text = "fragile" }));
            foreach (string id in new[] { "", ".." }) Expect.Equal("id", (await Expect.FailureAsync<ArgumentException>(() => orders.AddPhotosAsync(id, []))).ParamName);

            // --- [FAILURES]

            ApiException<GetOrderFailure> missing = await Expect.FailureAsync<ApiException<GetOrderFailure>>(() => orders.GetOrderAsync(0));
            Expect.Equal<(HttpStatusCode?, GetOrderFailure, string)>((HttpStatusCode.NotFound, new GetOrderFailure.NotFound(new() { Title = "none" }), "GET /orders/0 answered 404 Not Found"), (missing.StatusCode, missing.Failure, missing.Message));
            ApiException<CancelOrderFailure> refused = await Expect.FailureAsync<ApiException<CancelOrderFailure>>(() => orders.CancelOrderAsync(0));
            Expect.Equal<CancelOrderFailure>(new CancelOrderFailure.Default(HttpStatusCode.Conflict, new() { Title = "shipped" }), refused.Failure);
            foreach ((long id, HttpStatusCode status, string type, string body) in new[]
            {
                (1, HttpStatusCode.NotFound, "text/plain", "404 page not found"),
                (5, HttpStatusCode.OK, "application/json", ""),
                (6, HttpStatusCode.NonAuthoritativeInformation, "application/json", "{\"id\":6,\"state\":\"open\"}"),
                (8, HttpStatusCode.OK, "text/html", "{\"id\":8,\"state\":\"open\"}"),
            })
            {
                UndocumentedAnswerException other = await Expect.FailureAsync<UndocumentedAnswerException>(() => orders.GetOrderAsync(id));
                Expect.Equal<(HttpStatusCode?, string?, string)>((status, type, body), (other.StatusCode, other.ContentHeaders.ContentType?.MediaType, other.BodyText));
            }

            // --- [CANCELLATION]

            using CancellationTokenSource stopping = new(TimeSpan.FromMilliseconds(50));
            await Expect.FailureAsync<OperationCanceledException>(() => orders.GetOrderAsync(2, cancellationToken: stopping.Token));
            using CancellationTokenSource leaving = new(TimeSpan.FromMilliseconds(200));
            await Expect.FailureAsync<OperationCanceledException>(async () => await orders.WatchOrdersAsync(With("x-endless", "yes"), leaving.Token).LastAsync());

            // --- [EVENTS]

            SseItem<WatchOrdersEvent>[] events = await orders.WatchOrdersAsync().ToArrayAsync();
            WatchOrdersEvent[] named = [new WatchOrdersEvent.Changed(new() { Id = 9007199254740993, State = new OrderState.Open(), Note = "é" }), new WatchOrdersEvent.Unrecognized("added", "unknown"), new WatchOrdersEvent.Closed("bye")];
            Expect.Equal(true, events[0].EventId is "7" && named.SequenceEqual(events.Select(static change => change.Data)));
            await foreach (SseItem<WatchOrdersEvent> change in orders.WatchOrdersAsync(With("x-endless", "yes")))
            {
                if (change.Data is WatchOrdersEvent.Closed("again")) break;
            }

            // --- [LINES]

            Expect.Equal("1, 9007199254740993, 3", string.Join(", ", await orders.ExportOrdersAsync().Select(static line => line.Id).ToArrayAsync()));
            List<long> whole = [];
            await Expect.FailureAsync<IOException>(() => CollectAsync(orders.ExportOrdersAsync(cut: true), whole));
            UndocumentedAnswerException broken = await Expect.FailureAsync<UndocumentedAnswerException>(() => CollectAsync(orders.ExportOrdersAsync(configure: With("x-broken", "yes")), whole));
            Expect.Equal(("1, 1, 9007199254740993", "{\"id\":3,\"state\":\"open\""), (string.Join(", ", whole), Encoding.UTF8.GetString(broken.Body.Span)));

            foreach (Action<HttpRequestMessage> other in new[] { With("x-type", "application/json"), With("x-status", "202") })
            {
                await Expect.FailureAsync<UndocumentedAnswerException>(async () => await orders.WatchOrdersAsync(other).CountAsync());
                await Expect.FailureAsync<UndocumentedAnswerException>(async () => await orders.ExportOrdersAsync(configure: other).CountAsync());
            }
        }

        using OrdersClient untrusted = new(leased with { Authority = null });
        Expect.Equal(true, (await Expect.FailureAsync<HttpRequestException>(() => untrusted.CancelOrderAsync(7))).InnerException is AuthenticationException);
    }

    private static string Variable(string name) => Environment.GetEnvironmentVariable(name) ?? throw new InvalidOperationException(name);

    private static Action<HttpRequestMessage> With(string header, string value) => request => request.Headers.Add(header, value);

    private static async Task CollectAsync(IAsyncEnumerable<Order> lines, List<long> whole)
    {
        await foreach (Order line in lines) whole.Add(line.Id);
    }
}
