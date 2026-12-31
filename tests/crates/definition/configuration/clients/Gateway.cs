global using Task = System.Threading.Tasks.Task;
using System.Net;
using System.Runtime.CompilerServices;
using System.Text;

// --- [TYPES] ---------------------------------------------------------------------------

internal sealed record Exchange(string Request, IReadOnlyDictionary<string, string> Headers, string Body);

// --- [FIXTURES] ------------------------------------------------------------------------

internal sealed class Gateway(params (HttpStatusCode Status, string? Type, string Body)[] answers) : HttpMessageHandler
{
    private readonly Queue<(HttpStatusCode Status, string? Type, string Body)> pending = new(answers);

    public List<Exchange> Exchanges { get; } = [];

    protected override async Task<HttpResponseMessage> SendAsync(HttpRequestMessage request, CancellationToken cancellationToken)
    {
        string body = request.Content is null ? "" : await request.Content.ReadAsStringAsync(cancellationToken);
        IEnumerable<KeyValuePair<string, IEnumerable<string>>> headers = request.Content is null ? request.Headers : request.Headers.Concat(request.Content.Headers);
        Exchanges.Add(new($"{request.Method} {request.RequestUri!.PathAndQuery}", headers.ToDictionary(static header => header.Key, static header => string.Join(", ", header.Value), StringComparer.OrdinalIgnoreCase), body));
        (HttpStatusCode status, string? type, string text) = pending.Dequeue();
        ByteArrayContent content = new(Encoding.UTF8.GetBytes(text));
        if (type is not null) content.Headers.TryAddWithoutValidation("Content-Type", type);
        return new(status) { Content = content, RequestMessage = request };
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

internal static class Expect
{
    public static void Equal<T>(T expected, T actual, [CallerArgumentExpression(nameof(actual))] string? subject = null)
    {
        if (!EqualityComparer<T>.Default.Equals(expected, actual)) throw new InvalidOperationException($"{subject} is {actual} and not {expected}");
    }

    public static async Task<TFailure> FailureAsync<TFailure>(Func<Task> call, [CallerArgumentExpression(nameof(call))] string? subject = null) where TFailure : Exception
    {
        try
        {
            await call();
        }
        catch (TFailure failure)
        {
            return failure;
        }

        throw new InvalidOperationException($"{subject} succeeded");
    }
}
