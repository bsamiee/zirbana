using System.Globalization;
using System.Reflection;
using System.Text;
using System.Text.Json;
using Zirbana;
using Zirbana.ServerApp;

foreach (string app in args)
{
    Type resources = Assembly.GetExecutingAssembly().GetType($"Zirbana.{app}App.Resources", throwOnError: true, ignoreCase: true)!;
    Func<string, string?>? source = app == "server" ? null : name => Environment.GetEnvironmentVariable($"{app}/{name}");
    Report(app, "whole", "", () => resources.GetMethod("Load")!.Invoke(null, [source])!);
    foreach (FieldInfo entry in resources.GetFields().Where(static entry => entry.FieldType.IsGenericType))
    {
        object resource = entry.GetValue(null)!;
        object[] taken = source is null ? [] : [source];
        MethodInfo read = resource.GetType().GetMethod("Read", [.. taken.Select(value => value.GetType())])!;
        Report(app, "alone", entry.Name, () => read.Invoke(resource, taken)!);
        if (Part(resource, "Request") is string request) Print(app, "fixture", entry.Name, $"[{JsonSerializer.Serialize(Part(resource, "Key"))},{request},{Part(resource, "Local")}]");
    }

    foreach (FieldInfo entry in Assembly.GetExecutingAssembly().GetType($"Zirbana.{app}App.Processes", throwOnError: false, ignoreCase: true)?.GetFields() ?? [])
    {
        object process = entry.GetValue(null)!;
        Print(app, "process", entry.Name, (string)process.GetType().GetProperty("Key")!.GetValue(process)!);
        int prefix = ((string)process.GetType().GetProperty("Variable")!.GetValue(process)!).Length + 1;
        Func<string, string?> leased = name => Environment.GetEnvironmentVariable($"leased/{name[prefix..]}");
        object connection = process.GetType().GetMethod("Read", [leased.GetType()])!.Invoke(process, [leased])!;
        foreach ((string name, string text) in Cells(entry.Name, connection)) Print(app, "process", name, text);
    }
}

static object? Part(object resource, string name) => resource.GetType().GetProperty(name)!.GetValue(resource);

static IEnumerable<(string Name, string Text)> Cells(string name, object? held) => held switch
{
    null => [(name, "absent")],
    string text => [(name, text)],
    bool flag => [(name, flag ? "true" : "false")],
    IFormattable number => [(name, number.ToString(null, CultureInfo.InvariantCulture))],
    ValueType secret => [(name, (string)secret.GetType().GetMethods().Single(method => method.IsSpecialName && method.ReturnType == typeof(string)).Invoke(null, [secret])!)],
    _ => held.GetType().GetConstructors().Single().GetParameters().SelectMany(field => Cells(name + field.Name, held.GetType().GetProperty(field.Name!)!.GetValue(held))),
};

static void Report(string app, string form, string entry, Func<object> read)
{
    try
    {
        object found = read();
        foreach ((string name, string text) in Cells(entry, found)) Print(app, form, name, text);
        foreach (string text in (string[])[found + Typed.Logged(found), JsonSerializer.Serialize(found)]) Print(app, "printed", entry, text);
    }
    catch (TargetInvocationException refusal) when (refusal.InnerException is InvalidOperationException error)
    {
        Print(app, $"{form} refused", entry, error.Message);
    }
}

static void Print(params string[] cells) => Console.Write(string.Join('\x1F', cells) + '\x1E');

static class Typed
{
    internal static (string, int, bool, long, Secret, IJobReceiver) Read(ResourceValues found) =>
        (found.Db.Host, found.Db.Port, found.Db.Tls, found.Retries, found.Login.ClientSecret, found.Inbox);

    internal static string Logged(object found)
    {
        using StringWriter log = new(CultureInfo.InvariantCulture);
        if (found is ResourceValues { Login.ClientSecret: var secret })
        {
            log.WriteLine(secret);
            log.WriteLine("secret: " + secret);
            log.WriteLine(new StringBuilder().Append(secret));
        }

        return log.ToString();
    }
}

class Resource<T>;

namespace _3d.my_api.System
{
    enum Clock;
}

namespace _3d.my_api.Zirbana
{
    enum Client;
}

namespace _3d.my_api.@event.server.Resources
{
    enum Messages;
}

namespace _3d.my_api.@event.server
{
    enum Connections;

    enum Environment;

    enum Fault;

    enum RelationalDatabaseConnection;

    enum Secret;

    enum Uri;

    enum Variables;
}
