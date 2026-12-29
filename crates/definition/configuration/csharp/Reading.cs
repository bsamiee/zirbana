namespace Zirbana;

using System;
using System.Collections.Generic;
using System.Data.Common;
using System.Globalization;
using System.Linq;
using System.Text.Encodings.Web;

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

public interface IJobReceiver : IJobQueue
{
    Secret Url { get; }

    Secret PoolUrl { get; }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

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
        Uri uri = new((string)url);
        string[] user = uri.UserInfo.Split(':', 2);
        DbConnectionStringBuilder keywords = new()
        {
            ["Host"] = uri.DnsSafeHost,
            ["Username"] = Uri.UnescapeDataString(user[0]),
            ["Port"] = uri.Port > 0 ? uri.Port : null,
            ["Password"] = user is [_, { Length: > 0 } password] ? Uri.UnescapeDataString(password) : null,
            ["Database"] = Uri.UnescapeDataString(uri.AbsolutePath.TrimStart('/')),
            ["SSL Mode"] = tls ? "VerifyFull" : "Disable",
        };
        foreach (string option in uri.Query.TrimStart('?').Split('&', StringSplitOptions.RemoveEmptyEntries).OrderBy(static option => option is "sslrootcert=system"))
        {
            if (option.Split('=', 2) is [var name, { Length: > 0 } value] && Keyword(name, Uri.UnescapeDataString(value)) is var (keyword, stated)) keywords[keyword] = stated;
        }

        return keywords;
    }

    private static (string Name, string Value)? Keyword(string name, string value) => name switch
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
        "sslrootcert" when value is "system" => ("SSL Mode", "VerifyFull"),
        "sslrootcert" => ("Root Certificate", value),
        "sslcert" => ("SSL Certificate", value),
        "sslkey" => ("SSL Key", value),
        "connect_timeout" => ("Timeout", value),
        "target_session_attrs" => ("Target Session Attributes", value),
        "channel_binding" => ("Channel Binding", value),
        "application_name" => ("Application Name", value),
        _ => null,
    };
}
