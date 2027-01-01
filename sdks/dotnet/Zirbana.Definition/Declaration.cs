using System.Collections;
using System.Diagnostics;
using System.Runtime.CompilerServices;

namespace Zirbana.Definition;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [RECORDS]

internal interface IFields
{
    IEnumerable<(string Key, object? Value)> Fields { get; }
}

internal sealed class Fields(params (string Key, object? Value)[] fields) : IFields
{
    IEnumerable<(string Key, object? Value)> IFields.Fields => fields;
}

internal sealed record Site(string File, int Line);

internal sealed record Call(string Builder, Site? Site) : IFields
{
    public string? Tag { get; init; }

    public (string Key, object? Value)[] Fields { get; init; } = [];

    public object? this[string key] => Array.Find(Fields, field => field.Key == key).Value;

    IEnumerable<(string Key, object? Value)> IFields.Fields => Fields;
}

internal sealed class Owned
{
    private Owned(IEnumerable rows) => Rows = rows;

    public IEnumerable Rows { get; }

    public static Owned? Of<T>(Dictionary<string, T>? rows) =>
        rows is null ? null : new(rows.ToDictionary(static row => row.Key, static row => Declared(row.Value), StringComparer.Ordinal));

    public static Owned? Of<T>(IEnumerable<T>? rows) => rows is null ? null : new(rows.Select(static row => Declared(row)).ToArray());

    private static object? Declared(object? value) => Choice.Unwrap(value) switch
    {
        Setting setting => setting.Producer,
        var row => row,
    };
}

// --- [CHOICES]

public abstract class Choice
{
    private protected Choice(object value) => Held = value;

    internal object Held { get; }

    internal static object? Unwrap(object? value) => value switch
    {
        Choice choice => Unwrap(choice.Held),
        PrivateSetting hidden => hidden.Setting,
        _ => value,
    };
}

public abstract class ExpressionChoice : Choice
{
    private protected ExpressionChoice(object value) : base(value) { }

    public void AppendLiteral(string text) => ((Expression)Held).AppendLiteral(text);

    public void AppendFormatted<T>(T value, int alignment = 0, string? format = null) => ((Expression)Held).AppendFormatted(value, alignment, format);
}

public sealed class Key<T> : Choice where T : Declaration
{
    private Key(object value) : base(value) { }

    public static implicit operator Key<T>(string key) => new(key);

    public static implicit operator Key<T>(T request) => new(request);
}

[CollectionBuilder(typeof(OneOrMany), nameof(OneOrMany.Create))]
public class OneOrMany<T> : Choice, IEnumerable<T> where T : notnull
{
    internal OneOrMany(object value) : base(value) { }

    public static implicit operator OneOrMany<T>(T item) => new(item);

    public IEnumerator<T> GetEnumerator() => (Held as IEnumerable<T> ?? [(T)Held]).GetEnumerator();

    IEnumerator IEnumerable.GetEnumerator() => GetEnumerator();
}

public static class OneOrMany
{
    public static OneOrMany<T> Create<T>(ReadOnlySpan<T> items) where T : notnull => new(items.ToArray());
}

// --- [DECLARATIONS]

internal interface IRecorded;

[StackTraceHidden]
public abstract class Declaration
{
    private string? _address;

    private protected Declaration(Call call) => Call = call;

    internal Call Call { get; }

    internal string? Reference => Identity ?? (Segment is { } segment && Call["name"] is string name ? $"{segment}:{name}" : _address);

    internal virtual string? Segment => null;

    internal virtual Declaration Sole => this;

    internal string? Address => _address ?? Identity;

    private string? Identity => Call.Tag is null ? Call["id"] as string : null;

    public sealed override string ToString() => Reference ?? $"{Call.Builder}(...)";

    // --- [ROWS]

    internal IEnumerable<IDictionary> Named => Call.Fields.Select(static entry => entry.Value).OfType<Owned>().Select(static owned => owned.Rows).OfType<IDictionary>();

    internal IEnumerable<Declaration> Listed =>
        Call.Fields.Select(static entry => entry.Value).OfType<Owned>().Where(static owned => owned.Rows is not IDictionary).SelectMany(static owned => owned.Rows.OfType<Declaration>());

    internal string[] Keys(object value) =>
        [.. from rows in Named from string key in rows.Keys where ReferenceEquals(rows[key], value) select key];

    internal static string Under(string[] keys, string advice) => keys is [] ? "under no key" : $"as {string.Join(" and ", keys)}. {advice}";

    // --- [SELECTION]

    private protected Output Field(string name) => new(this, name);

    private protected PrivateExpression PrivateField(string name) => new(Field(name));

    private protected T Select<T>(T part) where T : Declaration => Keys(part) switch
    {
        [var key] => (T)part.At($"{Reference}/{part.Segment}:{key}"),
        var keys => throw new ArgumentException($"{this} declares {part} {Under(keys, "Declare one for each key")}"),
    };

    private Declaration At(string address)
    {
        Declaration selected = (Declaration)MemberwiseClone();
        selected._address = address;
        return selected;
    }

    private protected IReadOnlyDictionary<string, T> Children<T>(string field, string kind, string implied, Func<Call, T> create)
    {
        IEnumerable<string> names = Call[field] is IDictionary { Count: > 0 } rows ? rows.Keys.Cast<string>() : [implied];
        return names.ToDictionary(static name => name, name => create(new(kind, null) { Fields = [("id", $"{Identity}/{kind}:{name}")] }), StringComparer.Ordinal);
    }

    private protected T Only<T>(string field, IReadOnlyDictionary<string, T> children) =>
        children.Count == 1 ? children.Values.Single() : throw new ArgumentException($"{this} has several {field}. Choose {string.Join(" or ", children.Keys)}");

    // --- [CONVERSIONS]

    internal static IEnumerable<(string Key, object? Value)> Parts(string builder, IEnumerable<object>? parts, params (string Field, Type Kind, bool IsSingle)[] fields)
    {
        ILookup<Type, object> given = (parts ?? []).ToLookup(static part => part.GetType());
        return fields.Select(field => (field.Field, given[field.Kind].ToArray() switch
        {
            [] => (object?)null,
            [var only] when field.IsSingle => only,
            [Declaration first, ..] when field.IsSingle => throw new ArgumentException($"{builder}() takes one {first.Call.Builder}"),
            var listed => Owned.Of(listed),
        }));
    }

    internal static object? SoleOf(object? value) => Choice.Unwrap(value) is Declaration declaration ? declaration.Sole : Choice.Unwrap(value);

    internal static Owned? Linked<T>(Dictionary<string, T>? rows, string tag) =>
        Owned.Of(rows?.ToDictionary(static row => row.Key, row => SoleOf(row.Value) is var part && part is IRecorded or Declaration { Call.Site: null } ? new Fields((tag, part)) : part, StringComparer.Ordinal));

    internal static Fields Copied(Declaration source, params string[] dropped) => new([.. source.Call.Fields.Where(field => !dropped.Contains(field.Key))]);
}
