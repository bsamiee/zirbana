using System;
using System.Collections.Generic;
using System.Data.Common;
using System.Globalization;
using System.Linq;

namespace Zirbana;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [READING]

public sealed class Resource<T>(string app, string variable, Func<Variables, string, T> find, string? request = null)
{
    public string App => app;

    public string Variable => variable;

    public string? Request => request;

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

// --- [JOBS]

public interface IJobSender
{
    string Store { get; }

    string Name { get; }
}

public interface IJobReceiver
{
    string Store { get; }

    string Name { get; }

    Secret Url { get; }

    Secret PoolUrl { get; }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

internal static class PostgresKeywords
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
