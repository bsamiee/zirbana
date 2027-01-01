using System.Collections;
using System.Collections.Immutable;
using System.Diagnostics.CodeAnalysis;
using System.Globalization;
using System.Reflection;
using System.Text;
using System.Text.Json.Nodes;
using System.Text.Json.Serialization;

namespace Zirbana.Definition;

// --- [TYPES] ---------------------------------------------------------------------------

internal sealed record Position(ImmutableList<object> Path, Site? Site, ImmutableStack<object> Above)
{
    public static Position Root { get; } = new([], null, []);

    public bool Declares(Declaration declaration) => !Above.IsEmpty && Above.Peek() is Owned owned && (declaration.Address is null || owned.Rows is not IDictionary);

    public Position At(object step) => this with { Path = Path.Add(step) };

    public Position In(object holder) => this with { Above = Above.Push(holder) };

    public override string ToString() => string.Concat(Path.Select(static step => step is int index ? $"[{index}]" : $".{step}")).TrimStart('.');
}

internal sealed class Evaluation
{
    private readonly Dictionary<string, Position> _calls = new(StringComparer.Ordinal);
    private readonly List<string> _refusals = [];

    private Evaluation(Declaration declaration) => Document = Write(declaration, Position.Root);

    public JsonNode? Document { get; }

    public IReadOnlyList<string> Refusals => _refusals;

    public JsonArray Positions => new([.. _calls.Values.Select(static call => new JsonArray(new JsonArray([.. call.Path.Select(Step)]), RelativePath(call.Site!), call.Site!.Line))]);

    public JsonObject Reads => new()
    {
        ["paths"] = new JsonArray([.. _calls.Values.Select(static call => Path.GetFullPath(call.Site!.File)).Distinct().Select(static path => JsonValue.Create(path))]),
        ["coverage"] = "partial",
    };

    public static Evaluation Of(Declaration declaration) => new(declaration);

    // --- [VALUES]

    [UnconditionalSuppressMessage("Trimming", "IL2075", Justification = "The trimmer keeps every field of an enum, and each enum of a definition names its fields")]
    private JsonNode? Write(object? value, Position position) => value switch
    {
        null => null,
        string text when Encoding.UTF8.GetString(Encoding.UTF8.GetBytes(text)) == text => JsonValue.Create(text),
        string => Refuse(position, "text with half a character, which is no Unicode"),
        JsonNode node => node.DeepClone(),
        bool flag => JsonValue.Create(flag),
        long number => JsonValue.Create(number),
        double number when double.IsFinite(number) => JsonNode.Parse(Fraction(number)),
        Enum word => JsonValue.Create(word.GetType().GetField($"{word}")!.GetCustomAttribute<JsonStringEnumMemberNameAttribute>()!.Name),
        Choice => Write(Choice.Unwrap(value), position),
        DeclaredSetting { Call.Site: { } site } setting when position.Declares(setting) => Write(setting.Value, Record(position.In(setting), site)),
        DeclaredSetting setting => Write(new Setting(setting), position),
        Output output => Resolve(output.Producer, output.Name, position, address => new JsonObject { ["output"] = new JsonObject { ["from"] = address, ["field"] = output.Field } }),
        Expression expression => Write(expression.Content, position),
        IRecorded and Declaration { Reference: { } address, Call.Site: { } site } => Write(address, Record(position, site)),
        Declaration { Reference: { } reference } declaration when !position.Declares(declaration) => JsonValue.Create(reference),
        Declaration { Segment: not null } request when !position.Above.IsEmpty && !position.Declares(request) => Declarations(position).FirstOrDefault(static holder => holder.Named.Any()) is { } app
            ? WriteKey(request, app, position)
            : Resolve(request, $"{request}", position, static address => JsonValue.Create(address)),
        Declaration declaration => WriteCall(declaration.Call, position.In(declaration)),
        Call call => WriteCall(call, position.In(call)),
        IFields record => WriteFields(record, position.In(record)),
        Owned owned => WriteRows(owned.Rows, position.In(owned)),
        _ when position.Above.Any(holder => ReferenceEquals(holder, value)) => Refuse(position, "itself"),
        PublicTree data => Write(data.Content, position),
        Tree { Content: Dictionary<string, Tree?> entries } => new JsonObject { ["object"] = WriteRows(entries, position.In(value).At("object")) },
        Tree { Content: Tree[] items } => new JsonObject { ["array"] = WriteRows(items, position.In(value).At("array")) },
        Tree { Content: var content } => Write(content, position),
        IEnumerable rows => WriteRows(rows, position.In(value)),
        _ => Refuse(position, Convert.ToString(value, CultureInfo.InvariantCulture) ?? value.GetType().Name),
    };

    private static string Fraction(double number)
    {
        string text = number.ToString("R", CultureInfo.InvariantCulture);
        return text.AsSpan().ContainsAny('.', 'E') ? text : $"{text}.0";
    }

    private JsonObject WriteCall(Call call, Position position)
    {
        Position located = call.Site is { } site ? Record(position, site) : position;
        return call.Tag is { } tag ? new JsonObject { [tag] = WriteFields(call, located.At(tag)) } : WriteFields(call, located);
    }

    private JsonObject WriteFields(IFields record, Position position) =>
        new(record.Fields.Where(static field => field.Value is not null).Select(field => KeyValuePair.Create(field.Key, Write(field.Value, position.At(field.Key)))));

    private JsonNode WriteRows(IEnumerable rows, Position position) => rows switch
    {
        IDictionary entries => new JsonObject(entries.Keys.Cast<string>().Select(key => KeyValuePair.Create(key, Write(entries[key], position.At(key))))),
        _ => new JsonArray([.. rows.Cast<object?>().Select((row, index) => Write(row, position.At(index)))]),
    };

    // --- [REFERENCES]

    private JsonNode? WriteKey(Declaration request, Declaration app, Position position) => app.Keys(request) switch
    {
        [var key] => JsonValue.Create(key),
        var keys => Refuse(position, $"{request}, which {app} declares {Declaration.Under(keys, "State one of these keys")}"),
    };

    private JsonNode? Resolve(Declaration producer, string name, Position position, Func<string, JsonNode?> write)
    {
        bool Holds(Declaration holder) => holder.Keys(producer) is not [];
        Declaration[] above = [.. Declarations(position)];
        Declaration[] holders = above.FirstOrDefault(Holds) is { } nearest ? [nearest] : [.. above.TakeLast(1).SelectMany(static root => root.Listed).Where(Holds)];
        string[] addresses = producer.Address is { } address ? [address] : [.. from holder in holders from key in holder.Keys(producer) select $"{holder}/{producer.Segment}:{key}"];
        return addresses switch
        {
            [var only] => write(only),
            [] => Refuse(position, $"{name}, which no app declares"),
            _ when holders is [var holder] => Refuse(position, $"{name}, which {holder} declares {Declaration.Under(holder.Keys(producer), "Declare one for each key")}"),
            _ => Refuse(position, $"{name}, which is {string.Join(" and ", addresses)}. Take it from one app, as `api.Resource(db)` or `api.Setting(title)` does"),
        };
    }

    private static IEnumerable<Declaration> Declarations(Position position) => position.Above.OfType<Declaration>();

    // --- [POSITIONS]

    private Position Record(Position position, Site site)
    {
        Position located = position with { Site = site };
        _calls[string.Join('\0', position.Path)] = located;
        return located;
    }

    private JsonNode? Refuse(Position position, string content)
    {
        string line = position.Site is { } site ? $"{RelativePath(site)}:{site.Line}: " : "";
        _refusals.Add($"{line}the value at `{position}` holds {content}");
        return null;
    }

    private static string RelativePath(Site site) => Path.GetRelativePath(Directory.GetCurrentDirectory(), site.File);

    private static JsonNode? Step(object step) => step is int index ? JsonValue.Create(index) : JsonValue.Create((string)step);
}

// --- [ENTRY_POINTS] --------------------------------------------------------------------

public sealed partial class Backend
{
    /// <summary>Writes the document of this backend into the folder the engine names, or to standard output without one.</summary>
    /// <param name="args">Arguments of the program.</param>
    /// <returns>Exit status of the program: 0, or 1 when the document cannot hold a value.</returns>
    public int Write(string[] args)
    {
        Evaluation evaluation = Evaluation.Of(this);
        return (evaluation.Refusals, args) switch
        {
            ([_, ..], _) => Print(Console.Error, string.Join('\n', evaluation.Refusals), 1),
            (_, [var folder, ..]) => Save(folder, evaluation),
            _ => Print(Console.Out, evaluation.Document!.ToJsonString(), 0),
        };
    }

    private static int Print(TextWriter writer, string text, int status)
    {
        writer.WriteLine(text);
        System.Environment.ExitCode = status;
        return status;
    }

    private static int Save(string folder, Evaluation evaluation)
    {
        foreach ((string name, JsonNode? content) in new (string, JsonNode?)[] { ("document", evaluation.Document), ("positions", evaluation.Positions), ("reads", evaluation.Reads) })
        {
            File.WriteAllText(Path.Combine(folder, $"{name}.json"), content!.ToJsonString());
        }

        return 0;
    }
}
