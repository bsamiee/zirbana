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

    internal Setting(object value, Site site) : base(null, "value") => (Value, Site) = (value, site);

    internal object Value { get; }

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

// --- [PRIVACY]

public class PrivateExpression : Expression
{
    internal PrivateExpression(object content) : base(content) { }

    internal override string Name => Content is Expression held ? held.Name : base.Name;
}

public sealed class PrivateSetting : PrivateExpression
{
    internal PrivateSetting(Setting setting) : base(setting) => Setting = setting;

    internal Setting Setting { get; }
}

[InterpolatedStringHandler]
[StackTraceHidden]
public sealed class PublicExpression : ExpressionChoice
{
    internal const string Refusal =
        "What stands here counts as public, and this value is private. A build takes private values in `secrets`, and data without any as `Json(new PublicTree { … })`. A setting, `Base64` and `LocalValue` take text with a private part as `Private($\"…\")`";

    public PublicExpression(int literalLength, int formattedCount) : base(new Expression(literalLength, formattedCount)) { }

    private PublicExpression(object value) : base(value) { }

    public static implicit operator PublicExpression(string text) => new((object)text);

    public static implicit operator PublicExpression(long number) => new((object)number);

    public static implicit operator PublicExpression(bool flag) => new((object)flag);

    public static implicit operator PublicExpression(Expression value) => new((object)value);

    [Obsolete(Refusal, error: true)]
    public static implicit operator PublicExpression(PrivateExpression value) => new((object)value);

    [Obsolete(Refusal, error: true)]
    public void AppendFormatted(PrivateExpression value, int alignment = 0, string? format = null) => base.AppendFormatted(value, alignment, format);
}

// --- [VARIABLES]

public sealed class Variables : Choice
{
    public Variables() : base(new Dictionary<string, object?>(StringComparer.Ordinal)) { }

    private Variables(IEnumerable<KeyValuePair<string, object?>> values) : base(new Dictionary<string, object?>(values, StringComparer.Ordinal)) { }

    public Expression this[string name]
    {
        set => ((Dictionary<string, object?>)Held)[name] = value;
    }

    public static implicit operator Variables(Dictionary<string, Expression> values) => new(values.Select(static entry => KeyValuePair.Create(entry.Key, (object?)entry.Value)));

    public static implicit operator Variables(Dictionary<string, PublicExpression> values) => new(values.Select(static entry => KeyValuePair.Create(entry.Key, (object?)entry.Value)));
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

[CollectionBuilder(typeof(PublicTree), nameof(PublicTree.Create))]
[InterpolatedStringHandler]
[StackTraceHidden]
public sealed class PublicTree : IEnumerable<PublicTree?>
{
    public PublicTree() => Content = new();

    public PublicTree(int literalLength, int formattedCount) => Content = new(literalLength, formattedCount);

    private PublicTree(Tree content) => Content = content;

    internal Tree Content { get; }

    public PublicTree? this[string key]
    {
        set => Content[key] = value?.Content;
    }

    public static implicit operator PublicTree(string text) => new((Tree)text);

    public static implicit operator PublicTree(long number) => new((Tree)number);

    public static implicit operator PublicTree(double number) => new((Tree)number);

    public static implicit operator PublicTree(bool flag) => new((Tree)flag);

    public static implicit operator PublicTree(Expression value) => new((Tree)value);

    [Obsolete(PublicExpression.Refusal, error: true)]
    public static implicit operator PublicTree(PrivateExpression value) => new((Tree)value);

    public static PublicTree Create(ReadOnlySpan<PublicTree?> items) => new(Tree.Create([.. items.ToArray().Select(static item => item?.Content)]));

    public void AppendLiteral(string text) => Content.AppendLiteral(text);

    public void AppendFormatted<T>(T value, int alignment = 0, string? format = null) => Content.AppendFormatted(value, alignment, format);

    [Obsolete(PublicExpression.Refusal, error: true)]
    [OverloadResolutionPriority(1)]
    public void AppendFormatted(PrivateExpression value, int alignment = 0, string? format = null) => Content.AppendFormatted(value, alignment, format);

    public IEnumerator<PublicTree?> GetEnumerator() => Content.Select(static item => item is null ? null : new PublicTree(item)).GetEnumerator();

    IEnumerator IEnumerable.GetEnumerator() => GetEnumerator();
}

// --- [OPERATIONS] ----------------------------------------------------------------------

public static partial class Builders
{
    /// <summary>Value of an app that other values can use. State it under a key in the settings of the app.</summary>
    /// <param name="value">Text, a whole number, a flag or another value.</param>
    public static Setting Setting(PublicExpression value, [CallerFilePath] string sourceFilePath = "", [CallerLineNumber] int sourceLineNumber = 0) =>
        new(value, new(sourceFilePath, sourceLineNumber));

    /// <summary>Private value of an app that other values can use. State it under a key in the settings of the app.</summary>
    /// <param name="value">Secret, or another private value.</param>
    public static PrivateSetting Setting(PrivateExpression value, [CallerFilePath] string sourceFilePath = "", [CallerLineNumber] int sourceLineNumber = 0) =>
        new(new Setting(value, new(sourceFilePath, sourceLineNumber)));

    /// <summary>Text or another value that has a private part. Settings, <c>Base64</c> and <c>LocalValue</c> then count as private too.</summary>
    /// <param name="value">Interpolated text with a private part, such as <c>$"{db.User}:{db.Password}"</c>.</param>
    public static PrivateExpression Private(Expression value) => new(value);
}
