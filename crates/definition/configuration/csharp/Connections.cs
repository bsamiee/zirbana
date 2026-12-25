using System;
using System.Collections.Generic;
using System.Data.Common;
using System.Globalization;
using System.Linq;

namespace Zirbana;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [READING]

public sealed class Resource<T>(string app, string variable, Func<Variables, string, T> find)
{
    public T Read() => Read(Environment.GetEnvironmentVariable);

    public T Read(Func<string, string?> source)
    {
        Variables variables = new(source);
        T found = Find(variables);
        return variables.Faults is [] ? found : throw new ResourceException(app, variables.Faults);
    }

    public T Find(Variables variables) => find(variables, variable);
}

public sealed class Variables(Func<string, string?> source)
{
    private delegate bool Parser<T>(string text, out T value);

    private readonly List<Fault> faults = [];

    public IReadOnlyList<Fault> Faults => faults;

    public string Text(string name)
    {
        if (source(name) is { } text) return text;
        faults.Add(new(name, null, null));
        return "";
    }

    public Secret Secret(string name) => Text(name);

    public int Port(string name) => Parsed(name, "a port from 1 to 65535", static (string text, out int port) =>
        int.TryParse(text, NumberStyles.None, CultureInfo.InvariantCulture, out port)
        && port is > 0 and <= ushort.MaxValue && port.ToString(CultureInfo.InvariantCulture) == text);

    public long Integer(string name) => Parsed(name, "a whole number", static (string text, out long integer) =>
        long.TryParse(text, NumberStyles.AllowLeadingSign, CultureInfo.InvariantCulture, out integer) && integer.ToString(CultureInfo.InvariantCulture) == text);

    public bool Flag(string name) => Parsed(name, "true or false", static (string text, out bool flag) => (flag = text is "true") || text is "false");

    private T Parsed<T>(string name, string expected, Parser<T> parse)
    {
        if (source(name) is { } text)
        {
            if (parse(text, out T value)) return value;
            faults.Add(new(name, text, expected));
        }
        else
        {
            faults.Add(new(name, null, null));
        }

        return default!;
    }
}

// --- [FAILURES]

public sealed record Fault(string Variable, string? Value, string? Expected)
{
    public override string ToString() => Value is null ? $"{Variable} is not set" : $"{Variable} holds \"{Value}\", not {Expected}";
}

public sealed class ResourceException(string app, IReadOnlyList<Fault> faults)
    : InvalidOperationException($"app {app} cannot read its resources: {string.Join(", ", faults)}: start it with `zirbana exec app:{app} -- <command>`")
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

    public static implicit operator string(Secret secret) => secret.value ?? "";

    public override string ToString() => "<hidden>";
}

// --- [CONNECTIONS]

public sealed record RelationalDatabaseConnection(string Host, int Port, string User, Secret Password, string Database, Secret Url, Secret PoolUrl, Secret ReadUrl, bool Tls)
{
    public Secret ConnectionString => PostgresKeywords.Direct(Url, Tls);

    public Secret PoolConnectionString => PostgresKeywords.Pooled(PoolUrl, Tls);

    public Secret ReadConnectionString => PostgresKeywords.Direct(ReadUrl, Tls);

    public static RelationalDatabaseConnection Read(Variables variables, string name) => new(
        variables.Text($"{name}_HOST"), variables.Port($"{name}_PORT"), variables.Text($"{name}_USER"), variables.Secret($"{name}_PASSWORD"), variables.Text($"{name}_DATABASE"),
        variables.Secret($"{name}_URL"), variables.Secret($"{name}_POOL_URL"), variables.Secret($"{name}_READ_URL"), variables.Flag($"{name}_TLS"));
}

public sealed record ObjectStorageConnection(
    string Endpoint, string Region, string Bucket, string AccessKeyId, Secret SecretAccessKey, bool Tls, bool ForcePathStyle, string RequestChecksumCalculation)
{
    public static ObjectStorageConnection Read(Variables variables, string name) => new(
        variables.Text($"{name}_ENDPOINT"), variables.Text($"{name}_REGION"), variables.Text($"{name}_BUCKET"), variables.Text($"{name}_ACCESS_KEY_ID"),
        variables.Secret($"{name}_SECRET_ACCESS_KEY"), variables.Flag($"{name}_TLS"), variables.Flag($"{name}_FORCE_PATH_STYLE"), variables.Text($"{name}_REQUEST_CHECKSUM_CALCULATION"));
}

public sealed record CacheConnection(string Host, int Port, string User, Secret Password, string Prefix, Secret Url, bool Tls)
{
    public static CacheConnection Read(Variables variables, string name) => new(
        variables.Text($"{name}_HOST"), variables.Port($"{name}_PORT"), variables.Text($"{name}_USER"), variables.Secret($"{name}_PASSWORD"),
        variables.Text($"{name}_PREFIX"), variables.Secret($"{name}_URL"), variables.Flag($"{name}_TLS"));
}

public sealed record KeyValueConnection(string Host, int Port, string User, Secret Password, string Prefix, Secret Url, bool Tls)
{
    public static KeyValueConnection Read(Variables variables, string name) => new(
        variables.Text($"{name}_HOST"), variables.Port($"{name}_PORT"), variables.Text($"{name}_USER"), variables.Secret($"{name}_PASSWORD"),
        variables.Text($"{name}_PREFIX"), variables.Secret($"{name}_URL"), variables.Flag($"{name}_TLS"));
}

public abstract record MessageConnection(string Store, Secret Url, Secret PoolUrl, string Name, bool Tls)
{
    public Secret ConnectionString => PostgresKeywords.Direct(Url, Tls);

    public Secret PoolConnectionString => PostgresKeywords.Pooled(PoolUrl, Tls);

    protected static T Read<T>(Variables variables, string name, Func<string, Secret, Secret, string, bool, T> create) => create(
        variables.Text($"{name}_STORE"), variables.Secret($"{name}_URL"), variables.Secret($"{name}_POOL_URL"), variables.Text($"{name}_NAME"), variables.Flag($"{name}_TLS"));
}

public sealed record QueueConnection(string Store, Secret Url, Secret PoolUrl, string Name, bool Tls) : MessageConnection(Store, Url, PoolUrl, Name, Tls)
{
    public static QueueConnection Read(Variables variables, string name) =>
        Read(variables, name, static (store, url, pool, queue, tls) => new QueueConnection(store, url, pool, queue, tls));
}

public sealed record QueueSenderConnection(string Store, Secret Url, Secret PoolUrl, string Name, bool Tls) : MessageConnection(Store, Url, PoolUrl, Name, Tls)
{
    public static QueueSenderConnection Read(Variables variables, string name) =>
        Read(variables, name, static (store, url, pool, queue, tls) => new QueueSenderConnection(store, url, pool, queue, tls));
}

public sealed record QueueReceiverConnection(string Store, Secret Url, Secret PoolUrl, string Name, bool Tls) : MessageConnection(Store, Url, PoolUrl, Name, Tls)
{
    public static QueueReceiverConnection Read(Variables variables, string name) =>
        Read(variables, name, static (store, url, pool, queue, tls) => new QueueReceiverConnection(store, url, pool, queue, tls));
}

public sealed record StreamConnection(string Store, Secret Url, Secret PoolUrl, string Name, string App, bool Tls) : MessageConnection(Store, Url, PoolUrl, Name, Tls)
{
    public static StreamConnection Read(Variables variables, string name)
    {
        string app = variables.Text($"{name}_APP");
        return Read(variables, name, (store, url, pool, stream, tls) => new StreamConnection(store, url, pool, stream, app, tls));
    }
}

public record IdentityConnection(string Issuer, string DiscoveryUrl, string JwksUrl, string Audience, bool Tls)
{
    public static IdentityConnection Read(Variables variables, string name) => new(
        variables.Text($"{name}_ISSUER"), variables.Text($"{name}_DISCOVERY_URL"), variables.Text($"{name}_JWKS_URL"), variables.Text($"{name}_AUDIENCE"), variables.Flag($"{name}_TLS"));
}

public sealed record IdentityPublicClientConnection(string Issuer, string DiscoveryUrl, string JwksUrl, string Audience, bool Tls, string ClientId, string Callback)
    : IdentityConnection(Issuer, DiscoveryUrl, JwksUrl, Audience, Tls)
{
    public static new IdentityPublicClientConnection Read(Variables variables, string name)
    {
        (string issuer, string discovery, string jwks, string audience, bool tls) = IdentityConnection.Read(variables, name);
        return new(issuer, discovery, jwks, audience, tls, variables.Text($"{name}_CLIENT_ID"), variables.Text($"{name}_CALLBACK"));
    }
}

public sealed record IdentityConfidentialClientConnection(
    string Issuer, string DiscoveryUrl, string JwksUrl, string Audience, bool Tls, string ClientId, Secret ClientSecret, string Callback, string Scopes)
    : IdentityConnection(Issuer, DiscoveryUrl, JwksUrl, Audience, Tls)
{
    public static new IdentityConfidentialClientConnection Read(Variables variables, string name)
    {
        (string issuer, string discovery, string jwks, string audience, bool tls) = IdentityConnection.Read(variables, name);
        return new(
            issuer, discovery, jwks, audience, tls, variables.Text($"{name}_CLIENT_ID"), variables.Secret($"{name}_CLIENT_SECRET"), variables.Text($"{name}_CALLBACK"),
            variables.Text($"{name}_SCOPES"));
    }
}

public sealed record ProcessConnection(string Host, int Port, string Url)
{
    public static ProcessConnection Read(Variables variables, string name) => new(variables.Text($"{name}_HOST"), variables.Port($"{name}_PORT"), variables.Text($"{name}_URL"));
}

// --- [OPERATIONS] ----------------------------------------------------------------------

file static class PostgresKeywords
{
    internal static string Direct(string url, bool tls) => Parse(url, tls).ConnectionString;

    internal static string Pooled(string url, bool tls)
    {
        DbConnectionStringBuilder keywords = Parse(url, tls);
        keywords["No Reset On Close"] = true;
        return keywords.ConnectionString;
    }

    private static DbConnectionStringBuilder Parse(string url, bool tls)
    {
        Uri uri = new(url);
        string[] user = uri.UserInfo.Split(':', 2);
        IEnumerable<(string Name, object? Value)> address =
        [
            ("Host", uri.DnsSafeHost),
            ("Username", Uri.UnescapeDataString(user[0])),
            ("Port", uri.Port > 0 ? uri.Port : null),
            ("Password", user is [_, { } password] ? Uri.UnescapeDataString(password) : null),
            ("Database", Uri.UnescapeDataString(uri.AbsolutePath.TrimStart('/'))),
            ("SSL Mode", tls ? "VerifyFull" : "Disable"),
        ];
        IEnumerable<(string Name, object? Value)> options =
            from part in uri.Query.TrimStart('?').Split('&', StringSplitOptions.RemoveEmptyEntries)
            let pair = part.Split('=', 2)
            where pair.Length == 2
            select Keyword(Uri.UnescapeDataString(pair[0]), Uri.UnescapeDataString(pair[1]));
        DbConnectionStringBuilder keywords = new();
        foreach ((string name, object? value) in address.Concat(options))
        {
            if (value is not (null or "") && name.Length > 0) keywords[name] = value;
        }

        return keywords;
    }

    private static (string Name, object? Value) Keyword(string name, string value) => name switch
    {
        "sslmode" => ("SSL Mode", value switch
        {
            "disable" => "Disable",
            "allow" => "Allow",
            "prefer" => "Prefer",
            "require" => "Require",
            "verify-ca" => "VerifyCA",
            "verify-full" => "VerifyFull",
            _ => value,
        }),
        "options" => ("Options", value),
        "sslrootcert" => ("Root Certificate", value),
        "sslcert" => ("SSL Certificate", value),
        "sslkey" => ("SSL Key", value),
        "connect_timeout" => ("Timeout", value),
        "target_session_attrs" => ("Target Session Attributes", value),
        "channel_binding" => ("Channel Binding", value),
        "application_name" => ("Application Name", value),
        _ => ("", null),
    };
}
