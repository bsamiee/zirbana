using System.Globalization;
using System.Reflection;
using System.Text.Json;
using Zirbana;
using Zirbana.ServerApp;

foreach (string app in args)
{
    Type resources = Assembly.GetExecutingAssembly().GetType($"Zirbana.{app}App.Resources", throwOnError: true, ignoreCase: true)!;
    Func<string, string?>? source = app == "server" ? null : name => Environment.GetEnvironmentVariable($"{app}/{name}");
    Report(app, "whole", "", () => resources.GetMethod("Load")!.Invoke(null, [source])!);
    foreach (FieldInfo entry in resources.GetFields())
    {
        object resource = entry.GetValue(null)!;
        object[] taken = source is null ? [] : [source];
        MethodInfo read = resource.GetType().GetMethod("Read", [.. taken.Select(value => value.GetType())])!;
        Report(app, "alone", entry.Name, () => read.Invoke(resource, taken)!);
        if (resource.GetType().GetProperty("Request")!.GetValue(resource) is string request) Print(app, "fixture", entry.Name, request);
    }
}

static IEnumerable<(string Name, string Text)> Cells(string name, object held) => held switch
{
    string text => [(name, text)],
    bool flag => [(name, flag ? "true" : "false")],
    IFormattable number => [(name, number.ToString(null, CultureInfo.InvariantCulture))],
    ValueType secret => [(name, (string)secret.GetType().GetMethods().Single(method => method.Name == "op_Implicit" && method.ReturnType == typeof(string)).Invoke(null, [secret])!)],
    _ => held.GetType().GetConstructors().Single().GetParameters().SelectMany(field => Cells(name + field.Name, held.GetType().GetProperty(field.Name!)!.GetValue(held)!)),
};

static void Report(string app, string form, string entry, Func<object> read)
{
    try
    {
        object found = read();
        foreach ((string name, string text) in Cells(entry, found)) Print(app, form, name, text);
        foreach (string text in (string[])[found.ToString()!, JsonSerializer.Serialize(found)]) Print(app, "printed", entry, text);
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
