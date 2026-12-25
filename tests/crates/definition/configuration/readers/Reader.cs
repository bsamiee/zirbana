using System.Globalization;
using System.Reflection;
using System.Text.Json;

string[][] rows = [.. File.ReadLines(args[0]).Select(line => line.Split('\t'))];
foreach (string app in args[1..])
{
    Type resources = Assembly.GetExecutingAssembly().GetTypes().Single(type => type.Name == "Resources" && string.Equals(type.Namespace, $"Studio.{app}", StringComparison.OrdinalIgnoreCase));
    string? Source(string name) => rows.FirstOrDefault(row => row[0] == app && row[1] == name)?[2];
    Report([app, "whole", ""], () => resources.GetMethod("Load")!.Invoke(null, [app == "server" ? null : (Func<string, string?>)Source])!, found =>
    {
        foreach (ParameterInfo entry in Parameters(found))
        {
            foreach ((string property, string held) in Cells(Held(found, entry))) Print(app, "whole", entry.Name!, property, held);
        }

        foreach (string form in (string[])[found.ToString()!, JsonSerializer.Serialize(found)]) Print(app, "printed", "", "", form);
    });
    foreach (FieldInfo entry in resources.GetFields())
    {
        object resource = entry.GetValue(null)!;
        MethodInfo read = resource.GetType().GetMethod("Read", [typeof(Func<string, string?>)])!;
        Report([app, "alone", entry.Name], () => read.Invoke(resource, [(Func<string, string?>)Source])!, found =>
        {
            foreach ((string property, string held) in Cells(found)) Print(app, "alone", entry.Name, property, held);
        });
    }
}

static ParameterInfo[] Parameters(object record) => record.GetType().GetConstructors().Single().GetParameters();

static object Held(object record, ParameterInfo parameter) => record.GetType().GetProperty(parameter.Name!)!.GetValue(record)!;

static IEnumerable<(string Property, string Held)> Cells(object value) =>
    value.GetType().GetMethod("Read") is null ? [("", Text(value))] : Parameters(value).Select(parameter => (parameter.Name!, Text(Held(value, parameter))));

static string Text(object value) => value switch
{
    string text => text,
    bool flag => flag ? "true" : "false",
    IFormattable number => number.ToString(null, CultureInfo.InvariantCulture),
    _ => (string)value.GetType().GetMethods().Single(method => method.Name == "op_Implicit" && method.ReturnType == typeof(string)).Invoke(null, [value])!,
};

static void Report(string[] cells, Func<object> read, Action<object> show)
{
    object? found = null;
    try
    {
        found = read();
    }
    catch (TargetInvocationException refusal) when (refusal.InnerException is InvalidOperationException error)
    {
        Print([.. cells, "refused", error.Message]);
    }

    if (found is not null) show(found);
}

static void Print(params string[] cells) => Console.WriteLine(string.Join('\t', cells));
