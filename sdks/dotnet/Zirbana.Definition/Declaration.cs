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

    public string? Reference { get; init; }

    public (string Key, object? Value)[] Fields { get; init; } = [];

    IEnumerable<(string Key, object? Value)> IFields.Fields => Fields;
}

internal sealed class Owned
{
    private Owned(IEnumerable rows) => Rows = rows;

    public IEnumerable Rows { get; }

    public static Owned? Of<T>(Dictionary<string, T>? rows) =>
        rows is null ? null : new(rows.ToDictionary(static row => row.Key, static row => Choice.Unwrap(row.Value), StringComparer.Ordinal));

    public static Owned? Of<T>(IEnumerable<T>? rows) => rows is null ? null : new(rows.Select(static row => Choice.Unwrap(row)).ToArray());
}

// --- [CHOICES]

public abstract class Choice
{
    private protected Choice(object value) => Value = value;

    internal object Value { get; }

    internal static object? Unwrap(object? value) => value is Choice choice ? Unwrap(choice.Value) : value;
}

public abstract class ExpressionChoice : Choice
{
    private protected ExpressionChoice(object value) : base(value) { }

    public void AppendLiteral(string text) => ((Expression)Value).AppendLiteral(text);

    public void AppendFormatted<T>(T value, int alignment = 0, string? format = null) => ((Expression)Value).AppendFormatted(value, alignment, format);
}

public sealed class Key<T> : Choice where T : Declaration
{
    private Key(object value) : base(value) { }

    public static implicit operator Key<T>(string key) => new(key);

    public static implicit operator Key<T>(T request) => new(request);
}

[CollectionBuilder(typeof(OneOrMany), nameof(OneOrMany.Create))]
public sealed class OneOrMany<T> : Choice, IEnumerable<T> where T : notnull
{
    internal OneOrMany(object value) : base(value) { }

    public static implicit operator OneOrMany<T>(T item) => new(item);

    public IEnumerator<T> GetEnumerator() => (Value as IEnumerable<T> ?? [(T)Value]).GetEnumerator();

    IEnumerator IEnumerable.GetEnumerator() => GetEnumerator();
}

public static class OneOrMany
{
    public static OneOrMany<T> Create<T>(ReadOnlySpan<T> items) where T : notnull => new(items.ToArray());
}

// --- [DECLARATIONS]

internal interface IProducer
{
    string Name { get; }

    string? Address { get; }

    string? Segment { get; }

    IProducer At(string address);
}

[StackTraceHidden]
public abstract class Declaration : IProducer
{
    private string? _address;

    private protected Declaration(Call call) => Call = call;

    internal Call Call { get; }

    internal string? Reference => Call.Reference ?? _address;

    internal virtual string? Segment => null;

    internal virtual Declaration Sole => this;

    string IProducer.Name => ToString();

    string? IProducer.Address => _address ?? (Call.Tag is null ? Call.Reference : null);

    string? IProducer.Segment => Segment;

    public sealed override string ToString() => Reference ?? $"{Call.Builder}(...)";

    IProducer IProducer.At(string address)
    {
        Declaration selected = (Declaration)MemberwiseClone();
        selected._address = address;
        return selected;
    }

    // --- [ROWS]

    internal IEnumerable<IDictionary> Named => Call.Fields.Select(static entry => entry.Value).OfType<Owned>().Select(static owned => owned.Rows).OfType<IDictionary>();

    internal IEnumerable<Declaration> Listed =>
        Call.Fields.Select(static entry => entry.Value).OfType<Owned>().Where(static owned => owned.Rows is not IDictionary).SelectMany(static owned => owned.Rows.OfType<Declaration>());

    internal string[] Keys(object value) =>
        [.. from rows in Named from string key in rows.Keys where ReferenceEquals(rows[key], value) select key];

    internal static string Under(string[] keys, string advice) => keys is [] ? "under no key" : $"as {string.Join(" and ", keys)}. {advice}";

    // --- [SELECTION]

    private protected Output Field(string name) => new(this, name);

    private protected T Select<T>(T producer) where T : class, IProducer => Keys(producer) switch
    {
        [var key] => (T)producer.At($"{Reference}/{producer.Segment}:{key}"),
        var keys => throw new ArgumentException($"{this} declares {producer.Name} {Under(keys, "Declare one for each key")}"),
    };

    private protected T Only<T>(string field, IReadOnlyDictionary<string, T> children) =>
        children.Count == 1 ? children.Values.Single() : throw new ArgumentException($"{this} has several {field}. Choose {string.Join(" or ", children.Keys)}");

    // --- [CONVERSIONS]

    internal static Dictionary<string, T> Children<T>(string parent, string kind, string implied, IReadOnlyCollection<string>? names, Func<Call, T> create) =>
        (names is { Count: > 0 } ? names : [implied]).ToDictionary(static name => name, name => create(new(kind, null) { Reference = $"{parent}/{kind}:{name}" }), StringComparer.Ordinal);

    internal static object? SoleOf(object? value) => Choice.Unwrap(value) is Declaration declaration ? declaration.Sole : Choice.Unwrap(value);

    internal static Owned? Linked<T>(Dictionary<string, T>? rows, string tag) =>
        Owned.Of(rows?.ToDictionary(static row => row.Key, row => SoleOf(row.Value) is Declaration { Call.Site: null } child ? new Fields((tag, child)) : SoleOf(row.Value), StringComparer.Ordinal));

    internal static Fields Copied(Declaration source, params string[] dropped) => new([.. source.Call.Fields.Where(field => !dropped.Contains(field.Key))]);
}
