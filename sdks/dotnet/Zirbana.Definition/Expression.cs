using System.Collections;
using System.Diagnostics;
using System.Globalization;
using System.Runtime.CompilerServices;

namespace Zirbana.Definition;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [VALUES]

[InterpolatedStringHandler]
[StackTraceHidden]
public class Expression
{
    private readonly object _content;

    public Expression(int literalLength, int formattedCount) => _content = new List<object>();

    internal Expression(object content) => _content = content;

    internal virtual string Name => "The value";

    private protected virtual string? Text => Content is string or long or bool ? Convert.ToString(Content, CultureInfo.InvariantCulture) : null;

    internal object Content => _content switch
    {
        List<object> parts when parts.TrueForAll(static part => part is string) => string.Concat(parts),
        List<object> parts => new Fields(("join", new Fields(("parts", parts)))),
        _ => _content,
    };

    public static implicit operator Expression(string text) => new((object)text);

    public static implicit operator Expression(long number) => new((object)number);

    public static implicit operator Expression(bool flag) => new((object)flag);

    public void AppendLiteral(string text) => ((List<object>)_content).Add(text);

    public void AppendFormatted<T>(T value, int alignment = 0, string? format = null) => ((List<object>)_content).Add(value switch
    {
        Expression expression when (alignment, format) is (0, null) => (object)expression,
        Expression expression => expression.ToString(),
        Declaration declaration => throw new ArgumentException($"{declaration} has no text. Take one of its outputs, such as its URL"),
        _ => string.Format(CultureInfo.InvariantCulture, format is null ? $"{{0,{alignment}}}" : $"{{0,{alignment}:{format}}}", value),
    });

    public sealed override string ToString() =>
        Text ?? throw new InvalidOperationException($"{Name} has no text before the program runs. Interpolate it where an option takes an {nameof(Expression)}, without a format");
}

public class Output : Expression
{
    private readonly IProducer? _producer;

    internal Output(IProducer? producer, string field) : base(field) => (_producer, Field) = (producer, field);

    internal string Field { get; }

    internal IProducer Producer => _producer ?? (IProducer)this;

    internal override string Name => $"{Producer.Name}.{char.ToUpperInvariant(Field[0])}{Field[1..]}";

    private protected sealed override string? Text => null;
}

public sealed class Setting : Output, IProducer
{
    private string? _address;

    internal Setting(Expression value, Site site) : base(null, "value") => (Value, Site) = (value, site);

    internal Expression Value { get; }

    internal Site Site { get; }

    internal override string Name => _address ?? "Setting(...)";

    string IProducer.Name => Name;

    string? IProducer.Address => _address;

    string IProducer.Segment => "setting";

    IProducer IProducer.At(string address)
    {
        Setting selected = (Setting)MemberwiseClone();
        selected._address = address;
        return selected;
    }
}

// --- [TREES]

[CollectionBuilder(typeof(Tree), nameof(Tree.Create))]
[InterpolatedStringHandler]
[StackTraceHidden]
public sealed class Tree : IEnumerable<Tree?>
{
    public Tree() => Content = new Dictionary<string, Tree?>(StringComparer.Ordinal);

    public Tree(int literalLength, int formattedCount) => Content = new Expression(literalLength, formattedCount);

    private Tree(object content) => Content = content;

    internal object Content { get; }

    public Tree? this[string key]
    {
        get => Entries[key];
        set => Entries[key] = value;
    }

    private Dictionary<string, Tree?> Entries => Content as Dictionary<string, Tree?> ?? throw new InvalidOperationException("Only an object has keys");

    public static implicit operator Tree(string text) => new((object)text);

    public static implicit operator Tree(long number) => new((object)number);

    public static implicit operator Tree(double number) => new((object)number);

    public static implicit operator Tree(bool flag) => new((object)flag);

    public static implicit operator Tree(Expression value) => new((object)value);

    public static Tree Create(ReadOnlySpan<Tree?> items) => new((object)items.ToArray());

    public void AppendLiteral(string text) => ((Expression)Content).AppendLiteral(text);

    public void AppendFormatted<T>(T value, int alignment = 0, string? format = null) => ((Expression)Content).AppendFormatted(value, alignment, format);

    public IEnumerator<Tree?> GetEnumerator() => (Content as IEnumerable<Tree?> ?? []).GetEnumerator();

    IEnumerator IEnumerable.GetEnumerator() => GetEnumerator();
}

// --- [OPERATIONS] ----------------------------------------------------------------------

public static partial class Builders
{
    /// <summary>Value of an app that other values can use. State it under a key in the settings of the app.</summary>
    /// <param name="value">Text, a whole number, a flag or another value.</param>
    public static Setting Setting(Expression value, [CallerFilePath] string sourceFilePath = "", [CallerLineNumber] int sourceLineNumber = 0) =>
        new(value, new(sourceFilePath, sourceLineNumber));
}
