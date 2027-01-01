namespace Zirbana;

using System;
using System.Collections.Generic;
using System.Data.Common;
using System.Globalization;
using System.IO;
using System.Linq;
using System.Net;
using System.Net.Http;
using System.Net.Http.Headers;
using System.Security.Cryptography.X509Certificates;
using System.Text.Encodings.Web;
using System.Text.Json;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [READING]

public abstract class Resource(string app, string key, string variable, string? request, string? local)
{
    public string App => app;

    public string Key => key;

    public string Variable => variable;

    public string? Request => request;

    public string? Local => local;
}

public class Resource<T>(string app, string key, string variable, Func<Variables, string, T> find, string? request = null, string? local = null)
    : Resource(app, key, variable, request, local)
{
    public T Read() => Read(Environment.GetEnvironmentVariable, true);

    public T Read(Func<string, string?> source) => Read(source, false);

    public T Find(Variables variables) => find(variables, Variable);

    private T Read(Func<string, string?> source, bool isEnvironment)
    {
        Variables variables = new(source);
        T found = Find(variables);
        return variables.Faults is [] ? found : throw new ResourceException(App, variables.Faults, isEnvironment);
    }
}

public interface IProcess;

public sealed class Process<T>(string app, string key, string variable, Func<Variables, string, T> find) : Resource<T>(app, key, variable, find), IProcess;

public sealed class BackendApp(string name)
{
    public string Name => name;
}

public sealed class Variables(Func<string, string?> source)
{
    private delegate bool Parser<T>(string text, out T value);

    private readonly List<Fault> faults = [];

    public IReadOnlyList<Fault> Faults => faults;

    public static string Part(string name, string property) => name is "" ? property : $"{name}_{property}";

    public string Text(string name)
    {
        if (source(name) is { } text) return text;
        faults.Add(new(name, null, null));
        return "";
    }

    public string? OptionalText(string name) => source(name);

    public Secret Secret(string name) => Text(name);

    public int Port(string name) => Parsed(name, "a port from 1 to 65535", static (string text, out int port) =>
        int.TryParse(text, NumberStyles.None, CultureInfo.InvariantCulture, out port)
        && port is > 0 and <= ushort.MaxValue && port.ToString(CultureInfo.InvariantCulture) == text);

    public long Integer(string name) => Parsed(name, "a whole number", static (string text, out long integer) =>
        long.TryParse(text, NumberStyles.AllowLeadingSign, CultureInfo.InvariantCulture, out integer) && integer.ToString(CultureInfo.InvariantCulture) == text);

    public bool Flag(string name) => Parsed(name, "true or false", static (string text, out bool flag) => (flag = text is "true") || text is "false");

    private T Parsed<T>(string name, string expected, Parser<T> parse)
    {
        string? text = source(name);
        if (text is not null && parse(text, out T value)) return value;
        faults.Add(new(name, text, expected));
        return default!;
    }
}

public sealed record Unconnected
{
    public static Unconnected Read(Variables variables, string name) => new();
}

// --- [FAILURES]

public sealed record Fault(string Variable, string? Value, string? Expected)
{
    public override string ToString() => Value is null ? $"{Variable} is not set" : $"{Variable} holds \"{JavaScriptEncoder.UnsafeRelaxedJsonEscaping.Encode(Value)}\", not {Expected}";
}

public sealed class ResourceException(string app, IReadOnlyList<Fault> faults, bool isEnvironment)
    : InvalidOperationException($"app {app} cannot read its resources: {string.Join(", ", faults)}{(isEnvironment ? $": start it with `zirbana exec app:{app} -- <command>`" : "")}")
{
    public string App { get; } = app;

    public IReadOnlyList<Fault> Faults { get; } = faults;
}

// --- [VALUES]

public readonly record struct Secret
{
    private readonly string? value;

    private Secret(string value) => this.value = value;

    public static implicit operator Secret(string value) => new(value);

    public static explicit operator string(Secret secret) => secret.value ?? "";

    public override string ToString() => "<hidden>";
}

// --- [JOBS]

public interface IJobQueue
{
    string Store { get; }

    string Name { get; }
}

public interface IJobSender : IJobQueue;

public interface IJobSource<out TMessage> : IJobQueue
{
    Secret Url { get; }

    Secret PoolUrl { get; }

    string? Message { get; }
}

public interface IJobReceiver<out TMessage> : IJobSource<TMessage>;

public interface IJobReceiver : IJobReceiver<JsonElement>
{
    string? IJobSource<JsonElement>.Message => null;
}

public interface IStreamSubscriber<out TMessage> : IJobSource<TMessage>
{
    string App { get; }

    Secret ConnectionString { get; }

    Secret PoolConnectionString { get; }
}

public interface IStreamSubscriber : IStreamSubscriber<JsonElement>
{
    string? IJobSource<JsonElement>.Message => null;
}

// --- [PROCESSES]

/// <summary>Process that answers over HTTP or gRPC, of another app or leased by a test.</summary>
public interface IProcessConnection
{
    string Url { get; }

    string? Authority { get; }
}

/// <summary>File of a form. Every stream converts to it, and one that was opened from a file states its name. The caller disposes the stream.</summary>
public sealed record FilePart(Stream Content, string? FileName = null, string? ContentType = null)
{
    public static implicit operator FilePart(Stream content) => new(content, content is FileStream file ? Path.GetFileName(file.Name) : null);
}

/// <summary>Answer to a call of a process that is no result of it. <c>StatusCode</c> holds its status.</summary>
public abstract class ApiException : HttpRequestException
{
    private protected ApiException(string message, HttpResponseMessage response, ReadOnlyMemory<byte> body, string bodyText, Exception? cause = null)
        : base(message, cause, response.StatusCode) =>
        (Headers, ContentHeaders, Body, BodyText) = (response.Headers, response.Content.Headers, body, bodyText);

    public HttpResponseHeaders Headers { get; }

    public HttpContentHeaders ContentHeaders { get; }

    /// <summary>Bytes of the body, or of the line or event of a stream that could not be read.</summary>
    public ReadOnlyMemory<byte> Body { get; }

    /// <summary>The body as text, by the character set that the answer states or else UTF-8.</summary>
    public string BodyText { get; }

    private protected static string Describe(HttpResponseMessage response) =>
        $"{response.RequestMessage?.Method} {response.RequestMessage?.RequestUri?.AbsolutePath} answered {(int)response.StatusCode} {response.ReasonPhrase}".Trim();
}

/// <summary>Failure that the description of the process states for the operation, as one of its cases.</summary>
public sealed class ApiException<TFailure>(HttpResponseMessage response, TFailure failure, ReadOnlyMemory<byte> body = default, string bodyText = "")
    : ApiException(Describe(response), response, body, bodyText)
{
    public TFailure Failure => failure;
}

/// <summary>Answer that the description of the process does not state for the operation, by its status, its content type or its content.</summary>
public sealed class UndocumentedAnswerException(HttpResponseMessage response, ReadOnlyMemory<byte> body = default, string bodyText = "", Exception? cause = null)
    : ApiException(cause is null ? $"{Describe(response)} with {ContentType(response)}, which its description does not state" : $"{Describe(response)} with content in another form than its description states", response, body, bodyText, cause)
{
    private static string ContentType(HttpResponseMessage response) => response.Content.Headers.TryGetValues("Content-Type", out IEnumerable<string>? values) ? string.Join(", ", values) : "no content type";
}

// --- [OPERATIONS] ----------------------------------------------------------------------

public static class ProcessConnections
{
    extension(IProcessConnection connection)
    {
        /// <summary>
        /// Handler of an <c>HttpClient</c>. It trusts the authority of this connection and no other, follows no redirect and keeps no cookies between calls.
        /// Sessions under that authority are not resumed, as .NET 12 on Linux offers them to handlers that do not trust it.
        /// Like every <c>HttpClient</c>, it asks nobody whether a certificate was revoked. <c>SslOptions</c> can change that.
        /// </summary>
        public SocketsHttpHandler CreateHandler() => new()
        {
            AllowAutoRedirect = false,
            EnableMultipleHttp2Connections = true,
            SslOptions = { AllowTlsResume = connection.Authority is null, CertificateChainPolicy = connection.Authority is { } authority ? Trust(authority) : null },
            UseCookies = false,
        };
    }

    private static X509ChainPolicy Trust(string authority)
    {
        X509ChainPolicy policy = new() { RevocationMode = X509RevocationMode.NoCheck, TrustMode = X509ChainTrustMode.CustomRootTrust };
        policy.CustomTrustStore.ImportFromPemFile(authority);
        return policy;
    }
}

internal static class PostgresKeywords
{
    internal static Secret Direct(Secret url, bool tls) => Parse(url, tls).ConnectionString;

    internal static Secret Pooled(Secret url, bool tls)
    {
        DbConnectionStringBuilder keywords = Parse(url, tls);
        keywords["No Reset On Close"] = true;
        return keywords.ConnectionString;
    }

    private static DbConnectionStringBuilder Parse(Secret url, bool tls)
    {
        const string Separator = "://";
        string address = (string)url;
        string[] parts = address[(address.IndexOf(Separator, StringComparison.Ordinal) + Separator.Length)..].Split('?', 2);
        string[] location = parts[0].Split('/', 2);
        int login = location[0].LastIndexOf('@');
        string[] user = login < 0 ? [] : location[0][..login].Split(':', 2);
        (string Name, string Value)[] stated =
        [
            ("SSL Mode", tls ? "VerifyFull" : "Disable"),
            .. Hosts(Uri.UnescapeDataString(location[0][(login + 1)..])),
            ("Username", Uri.UnescapeDataString(user.ElementAtOrDefault(0) ?? "")),
            ("Password", Uri.UnescapeDataString(user.ElementAtOrDefault(1) ?? "")),
            ("Database", Uri.UnescapeDataString(location.ElementAtOrDefault(1) ?? "")),
            .. parts is [_, var options] ? Options(options) : [],
        ];
        DbConnectionStringBuilder keywords = new();
        foreach ((string name, string value) in stated.Where(static keyword => keyword.Value is not "")) keywords[name] = value;
        return keywords;
    }

    private static (string Name, string Value)[] Hosts(string hosts) => hosts.LastIndexOf(':') switch
    {
        _ when hosts.Contains(',') => [("Host", hosts)],
        int port when port > hosts.LastIndexOf(']') => [("Host", hosts[..port].Trim('[', ']')), ("Port", hosts[(port + 1)..])],
        _ => [("Host", hosts.Trim('[', ']'))],
    };

    private static IEnumerable<(string Name, string Value)> Options(string options) =>
        from option in options.Split('&', StringSplitOptions.RemoveEmptyEntries)
        orderby option is "sslrootcert=system"
        let parts = option.Split('=', 2)
        let keyword = parts is [var name, var value] ? Keyword(name, Uri.UnescapeDataString(value)) : null
        where keyword is not null
        select keyword.Value;

    private static (string Name, string Value)? Keyword(string name, string value) => name switch
    {
        "sslmode" => ("SSL Mode", value.Replace("-", "", StringComparison.Ordinal)),
        "host" => ("Host", value),
        "port" => ("Port", value),
        "user" => ("Username", value),
        "password" => ("Password", value),
        "dbname" => ("Database", value),
        "options" => ("Options", value),
        "sslrootcert" when value is "system" => ("SSL Mode", "VerifyFull"),
        "sslrootcert" => ("Root Certificate", value),
        "sslcert" => ("SSL Certificate", value),
        "sslkey" => ("SSL Key", value),
        "sslnegotiation" => ("SSL Negotiation", value),
        "connect_timeout" => ("Timeout", value),
        "target_session_attrs" => ("Target Session Attributes", value),
        "channel_binding" => ("Channel Binding", value),
        "application_name" => ("Application Name", value),
        _ => null,
    };
}
