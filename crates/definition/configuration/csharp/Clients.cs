namespace Zirbana;

using System;
using System.Buffers;
using System.Collections.Generic;
using System.IO;
using System.IO.Pipelines;
using System.Linq;
using System.Net;
using System.Net.Http;
using System.Net.Http.Headers;
using System.Net.ServerSentEvents;
using System.Runtime.CompilerServices;
using System.Text;
using System.Text.Json;
using System.Text.Json.Serialization;
using System.Text.Json.Serialization.Metadata;
using System.Threading;
using System.Threading.Tasks;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [CLIENTS]

/// <summary>Client of one described process. It adds no deadline and no retry to a call.</summary>
public abstract class ApiClientBase : IDisposable
{
    private readonly HttpClient http;

    private readonly HttpClient? owned;

    private readonly ApiContracts contracts;

    private protected ApiClientBase(IProcessConnection connection, JsonSerializerContext contracts)
        : this(new HttpClient(connection.CreateHandler()) { BaseAddress = new(connection.Url), Timeout = Timeout.InfiniteTimeSpan }, contracts) => owned = http;

    private protected ApiClientBase(HttpClient http, JsonSerializerContext contracts) => (this.http, this.contracts) = (http, new(contracts));

    /// <summary>Closes the connections, unless they belong to an <c>HttpClient</c> of the app.</summary>
    public void Dispose() => owned?.Dispose();

    private protected ApiRequest Request(string method, string path) => new(http, contracts, HttpMethod.Parse(method), path);
}

// --- [ENCODING]

internal enum ApiStyle
{
    Delimited,
    Exploded,
    Verbatim,
    Json,
}

internal sealed class ApiContracts(JsonSerializerContext context)
{
    internal JsonTypeInfo Of<T>() =>
        context.GetTypeInfo(typeof(T)) ?? context.GetTypeInfo(Nullable.GetUnderlyingType(typeof(T)) ?? typeof(T)) ?? throw new NotSupportedException($"{typeof(T)} is no type of this API");

    internal string? Text<T>(T value, ApiStyle style) => Text(value, style, static text => text);

    internal string? Text<T>(T value, ApiStyle style, Func<string, string> escape) => Members(value, style) switch
    {
        [] => null,
        var members => string.Join(',', members.Select(member => member.Name is null ? escape(member.Value) : $"{escape(member.Name)}{(style is ApiStyle.Exploded ? '=' : ',')}{escape(member.Value)}")),
    };

    internal (string? Name, string Value)[] Members<T>(T value, ApiStyle style)
    {
        JsonElement written = Write(value);
        return (style, written.ValueKind) switch
        {
            (_, JsonValueKind.Undefined or JsonValueKind.Null) => [],
            (ApiStyle.Json, _) => [(null, written.GetRawText())],
            (_, JsonValueKind.Array) => [.. from item in written.EnumerateArray() where item.ValueKind is not JsonValueKind.Null select ((string?)null, Scalar(item))],
            (_, JsonValueKind.Object) => [.. from field in written.EnumerateObject() where field.Value.ValueKind is not JsonValueKind.Null select ((string?)field.Name, Scalar(field.Value))],
            _ => [(null, Scalar(written))],
        };
    }

    private JsonElement Write<T>(T value) => value switch
    {
        null => default,
        JsonElement element => element,
        _ => JsonSerializer.SerializeToElement(value, Of<T>()),
    };

    private static string Scalar(JsonElement value) => value.ValueKind is JsonValueKind.String ? value.GetString()! : value.GetRawText();
}

// --- [REQUESTS]

internal sealed class ApiRequest(HttpClient http, ApiContracts contracts, HttpMethod method, string path)
{
    private readonly List<string> query = [];

    private readonly Dictionary<string, string> headers = new(StringComparer.OrdinalIgnoreCase);

    private string path = path;

    private HttpContent? content;

    private List<KeyValuePair<string, string>>? fields;

    private MultipartContent? parts;

    private HttpStatusCode? success;

    private Func<ApiAnswer, ApiException> refuse = static answer => answer.Undocumented();

    // --- [PARAMETERS]

    internal ApiRequest Path<T>(string name, T value, ApiStyle style = ApiStyle.Delimited, [CallerArgumentExpression(nameof(value))] string? argument = null)
    {
        (string placeholder, string text) = ($"{{{name}}}", contracts.Text(value, style, Uri.EscapeDataString) ?? "");
        path = string.Join('/', path.Split('/').Select(segment => segment.Replace(placeholder, text, StringComparison.Ordinal) switch
        {
            "" or "." or ".." when segment.Contains(placeholder, StringComparison.Ordinal) => throw new ArgumentException($"`{text}` in the place of `{placeholder}` leads to the path of another call", argument),
            var filled => filled,
        }));
        return this;
    }

    internal ApiRequest Query<T>(string name, T value, ApiStyle style = ApiStyle.Exploded)
    {
        query.AddRange(style switch
        {
            ApiStyle.Exploded => contracts.Members(value, style).Select(member => $"{Uri.EscapeDataString(member.Name ?? name)}={Uri.EscapeDataString(member.Value)}"),
            _ when contracts.Text(value, style, Uri.EscapeDataString) is { } text => [$"{Uri.EscapeDataString(name)}={text}"],
            _ => [],
        });
        return this;
    }

    internal ApiRequest Header<T>(string name, T value, ApiStyle style = ApiStyle.Delimited, [CallerArgumentExpression(nameof(value))] string? argument = null)
    {
        if (contracts.Text(value, style) is { } text) headers[name] = Line(text, argument);
        return this;
    }

    internal ApiRequest Cookie<T>(string name, T value, ApiStyle style = ApiStyle.Delimited, [CallerArgumentExpression(nameof(value))] string? argument = null)
    {
        string? written = style is ApiStyle.Verbatim ? contracts.Text(value, style) : contracts.Text(value, style, Uri.EscapeDataString);
        if (written is not { } text) return this;
        if (text.Contains(';')) throw new ArgumentException("A cookie ends at the `;` that this value holds", argument);
        string pair = $"{name}={Line(text, argument)}";
        headers["Cookie"] = headers.TryGetValue("Cookie", out string? others) ? $"{others}; {pair}" : pair;
        return this;
    }

    private static string Line(string text, string? argument) =>
        text.AsSpan().ContainsAny('\r', '\n', '\0') ? throw new ArgumentException("A header is one line, and this value holds more", argument) : text;

    // --- [BODIES]

    internal ApiRequest Json<T>(T value, string mediaType, bool isOmitted = false) =>
        isOmitted ? this : Hold(new ByteArrayContent(JsonSerializer.SerializeToUtf8Bytes(value, contracts.Of<T>())), mediaType);

    internal ApiRequest Text(string? value, string mediaType)
    {
        MediaTypeHeaderValue type = MediaTypeHeaderValue.Parse(mediaType);
        type.CharSet ??= Encoding.UTF8.WebName;
        content = value is null ? null : new StringContent(value, Encoding.GetEncoding(type.CharSet.Trim('"')), type);
        return this;
    }

    internal ApiRequest Bytes(Stream? value, string mediaType) => value is null ? this : Hold(new StreamContent(value), mediaType);

    internal ApiRequest Form()
    {
        fields ??= [];
        return this;
    }

    internal ApiRequest Field<T>(string name, T value, ApiStyle style = ApiStyle.Delimited)
    {
        if (contracts.Text(value, style) is { } text) Form().fields!.Add(new(name, text));
        return this;
    }

    internal ApiRequest Fields<T>(string name, IReadOnlyList<T>? values, ApiStyle style = ApiStyle.Delimited)
    {
        foreach (T value in values ?? []) Field(name, value, style);
        return this;
    }

    internal ApiRequest Multipart()
    {
        parts ??= new("form-data") { HeaderEncodingSelector = static (_, _) => Encoding.UTF8 };
        return this;
    }

    internal ApiRequest Part<T>(string name, T value, ApiStyle style = ApiStyle.Delimited, string? mediaType = null) => contracts.Text(value, style) is { } text
        ? Attach(new ByteArrayContent(Encoding.UTF8.GetBytes(text)), $"form-data; name=\"{Quoted(name)}\"", mediaType ?? (style is ApiStyle.Json ? "application/json" : null))
        : this;

    internal ApiRequest Parts<T>(string name, IReadOnlyList<T>? values, ApiStyle style = ApiStyle.Delimited, string? mediaType = null)
    {
        foreach (T value in values ?? []) Part(name, value, style, mediaType);
        return this;
    }

    internal ApiRequest File(string name, FilePart? file, string? mediaType = null) => file is null
        ? this
        : Attach(new StreamContent(file.Content), $"form-data; name=\"{Quoted(name)}\"; filename=\"{Quoted(file.FileName ?? name)}\"", file.ContentType ?? mediaType ?? "application/octet-stream");

    internal ApiRequest Files(string name, IReadOnlyList<FilePart>? files, string? mediaType = null)
    {
        foreach (FilePart file in files ?? []) File(name, file, mediaType);
        return this;
    }

    private ApiRequest Hold(HttpContent body, string mediaType)
    {
        body.Headers.ContentType = MediaTypeHeaderValue.Parse(mediaType);
        content = body;
        return this;
    }

    private ApiRequest Attach(HttpContent part, string disposition, string? mediaType)
    {
        part.Headers.TryAddWithoutValidation("Content-Disposition", disposition);
        if (mediaType is not null) part.Headers.ContentType = MediaTypeHeaderValue.Parse(mediaType);
        Multipart().parts!.Add(part);
        return this;
    }

    private static string Quoted(string text) => text.Replace("\"", "%22", StringComparison.Ordinal).Replace("\r", "%0D", StringComparison.Ordinal).Replace("\n", "%0A", StringComparison.Ordinal);

    // --- [ANSWERS]

    internal ApiRequest Accept(string mediaTypes)
    {
        headers["Accept"] = mediaTypes;
        return this;
    }

    internal ApiRequest Success(int status)
    {
        success = (HttpStatusCode)status;
        return this;
    }

    internal ApiRequest OnFailure<TFailure>(Func<ApiAnswer, TFailure> read) where TFailure : class
    {
        refuse = answer => answer.Failure(answer.Decode(read));
        return this;
    }

    internal async Task SendAsync(Action<HttpRequestMessage>? configure, CancellationToken cancellationToken) =>
        (await StartAsync(HttpCompletionOption.ResponseContentRead, null, configure, cancellationToken).ConfigureAwait(false)).Dispose();

    internal async Task<T> ReadAsync<T>(Func<ApiAnswer, T> read, Action<HttpRequestMessage>? configure, CancellationToken cancellationToken)
    {
        using HttpResponseMessage response = await StartAsync(HttpCompletionOption.ResponseContentRead, null, configure, cancellationToken).ConfigureAwait(false);
        return (await ApiAnswer.ReadAsync(response, contracts, cancellationToken).ConfigureAwait(false)).Decode(read);
    }

    internal async Task<Stream> OpenAsync(Action<HttpRequestMessage>? configure, CancellationToken cancellationToken)
    {
        HttpResponseMessage response = await StartAsync(HttpCompletionOption.ResponseHeadersRead, null, configure, cancellationToken).ConfigureAwait(false);
        return await response.Content.ReadAsStreamAsync(cancellationToken).ConfigureAwait(false);
    }

    internal async IAsyncEnumerable<T> LinesAsync<T>(string mediaType, Func<ApiContent, T> read, Action<HttpRequestMessage>? configure, [EnumeratorCancellation] CancellationToken cancellationToken)
    {
        using HttpResponseMessage response = await StartAsync(HttpCompletionOption.ResponseHeadersRead, mediaType, configure, cancellationToken).ConfigureAwait(false);
        Stream body = await response.Content.ReadAsStreamAsync(cancellationToken).ConfigureAwait(false);
        await foreach (byte[] line in ReadLinesAsync(PipeReader.Create(body), cancellationToken).ConfigureAwait(false))
        {
            if (line.AsSpan().ContainsAnyExcept(" \t\r"u8)) yield return Item(response, line, read);
        }
    }

    internal async IAsyncEnumerable<SseItem<T>> EventsAsync<T>(string mediaType, Func<string, ApiContent, T> read, Action<HttpRequestMessage>? configure, [EnumeratorCancellation] CancellationToken cancellationToken)
    {
        using HttpResponseMessage response = await StartAsync(HttpCompletionOption.ResponseHeadersRead, mediaType, configure, cancellationToken).ConfigureAwait(false);
        Stream body = await response.Content.ReadAsStreamAsync(cancellationToken).ConfigureAwait(false);
        SseParser<T> events = SseParser.Create(body, (name, data) => Item(response, data.ToArray(), item => read(name, item)));
        await foreach (SseItem<T> item in events.EnumerateAsync(cancellationToken).ConfigureAwait(false)) yield return item;
    }

    private T Item<T>(HttpResponseMessage response, byte[] bytes, Func<ApiContent, T> read) => new ApiAnswer(response, new(bytes, Encoding.UTF8, contracts)).Decode(answer => read(answer.Body));

    private static async IAsyncEnumerable<byte[]> ReadLinesAsync(PipeReader pipe, [EnumeratorCancellation] CancellationToken cancellationToken)
    {
        try
        {
            for (ReadResult read = default; !read.IsCompleted;)
            {
                read = await pipe.ReadAsync(cancellationToken).ConfigureAwait(false);
                ReadOnlySequence<byte> rest = read.Buffer;
                while (rest.PositionOf((byte)'\n') is { } end)
                {
                    yield return rest.Slice(0, end).ToArray();
                    rest = rest.Slice(rest.GetPosition(1, end));
                }

                if (read.IsCompleted) yield return rest.ToArray();
                pipe.AdvanceTo(rest.Start, rest.End);
            }
        }
        finally
        {
            await pipe.CompleteAsync().ConfigureAwait(false);
        }
    }

    // --- [EXCHANGES]

    private async Task<HttpResponseMessage> StartAsync(HttpCompletionOption completion, string? streamed, Action<HttpRequestMessage>? configure, CancellationToken cancellationToken)
    {
        HttpResponseMessage response = await http.SendAsync(Message(configure), completion, cancellationToken).ConfigureAwait(false);
        bool isResult = response.IsSuccessStatusCode && (success ?? response.StatusCode) == response.StatusCode;
        if (isResult && (streamed is null || ApiAnswer.Essence(streamed) == ApiAnswer.MediaType(response))) return response;
        using (response)
        {
            ApiAnswer answer = await ApiAnswer.ReadAsync(response, contracts, cancellationToken).ConfigureAwait(false);
            throw response.IsSuccessStatusCode ? answer.Undocumented() : refuse(answer);
        }
    }

    private HttpRequestMessage Message(Action<HttpRequestMessage>? configure)
    {
        Uri root = http.BaseAddress ?? throw new InvalidOperationException("The HttpClient of this API needs a BaseAddress");
        HttpRequestMessage message = new(method, $"{root.GetLeftPart(UriPartial.Path).TrimEnd('/')}{path}{(query is [] ? "" : "?")}{string.Join('&', query)}")
        {
            Content = (content ?? parts) ?? (fields is null ? null : new FormUrlEncodedContent(fields)),
            Version = http.DefaultRequestVersion,
            VersionPolicy = http.DefaultVersionPolicy,
        };
        configure?.Invoke(message);
        foreach ((string name, string value) in headers)
        {
            bool isStated = message.Headers.NonValidated.Contains(name) || message.Content?.Headers.NonValidated.Contains(name) is true;
            if (!isStated && !message.Headers.TryAddWithoutValidation(name, value)) (message.Content ??= new ByteArrayContent([])).Headers.TryAddWithoutValidation(name, value);
        }

        return message;
    }
}

// --- [DECODING]

internal sealed class ApiContent(byte[] bytes, Encoding encoding, ApiContracts contracts)
{
    internal byte[] Bytes => bytes;

    internal string Text => new StreamReader(new MemoryStream(bytes), encoding).ReadToEnd();

    internal T Json<T>(bool isNullable = false) =>
        JsonSerializer.Deserialize(new MemoryStream(bytes), contracts.Of<T>()) is T value ? value : isNullable ? default(T)! : throw new JsonException("The value is `null`, which its description does not state");
}

internal sealed class ApiAnswer(HttpResponseMessage response, ApiContent body)
{
    internal HttpStatusCode Status => response.StatusCode;

    internal ApiContent Body => body;

    internal byte[] Bytes => body.Bytes;

    internal string Text => body.Text;

    private bool IsJson => MediaType(response) is "" or [.., '/' or '+', 'j', 's', 'o', 'n'];

    internal T Json<T>(bool isNullable = false) => IsJson ? body.Json<T>(isNullable) : throw Undocumented();

    internal T Decode<T>(Func<ApiAnswer, T> read)
    {
        try
        {
            return read(this);
        }
        catch (JsonException cause)
        {
            throw Undocumented(cause);
        }
    }

    internal ApiException<TFailure> Failure<TFailure>(TFailure failure) => new(response, failure, Bytes, Text);

    internal UndocumentedAnswerException Undocumented(Exception? cause = null) => new(response, Bytes, Text, cause);

    internal static async Task<ApiAnswer> ReadAsync(HttpResponseMessage response, ApiContracts contracts, CancellationToken cancellationToken)
    {
        byte[] bytes = await response.Content.ReadAsByteArrayAsync(cancellationToken).ConfigureAwait(false);
        return new(response, new(bytes, Charset(response.Content.Headers.ContentType?.CharSet), contracts));
    }

    internal static string MediaType(HttpResponseMessage response) => response.Content.Headers.TryGetValues("Content-Type", out IEnumerable<string>? values) ? Essence(string.Join(',', values)) : "";

    internal static string Essence(string mediaType) => mediaType.Split(';', 2)[0].Trim().ToLowerInvariant();

    private static Encoding Charset(string? name)
    {
        try
        {
            return name is null ? Encoding.UTF8 : Encoding.GetEncoding(name.Trim('"'));
        }
        catch (ArgumentException)
        {
            return Encoding.UTF8;
        }
    }
}
