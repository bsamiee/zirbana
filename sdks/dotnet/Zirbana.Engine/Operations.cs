using System.Text.Json;
using System.Text.Json.Serialization;

namespace Zirbana.Operations;

// --- [TYPES] ---------------------------------------------------------------------------

public sealed class Operation<TInput, TOutput>
{
    internal string Name { get; }

    internal Operation(string name) => Name = name;
}

[JsonConverter(typeof(OptionalConverter<>))]
public readonly record struct Optional<T>
{
    public bool IsSet { get; }

    public T Value { get; }

    public Optional(T value) => (IsSet, Value) = (true, value);

    public static implicit operator Optional<T>(T value) => new(value);
}

public sealed class OptionalConverter<T> : JsonConverter<Optional<T>>
{
    public override Optional<T> Read(ref Utf8JsonReader reader, Type typeToConvert, JsonSerializerOptions options)
        => new(JsonSerializer.Deserialize(ref reader, options.GetTypeInfo<T>())!);

    public override void Write(Utf8JsonWriter writer, Optional<T> value, JsonSerializerOptions options)
        => JsonSerializer.Serialize(writer, value.Value, options.GetTypeInfo<T>());
}

public interface IWord<TSelf> where TSelf : IWord<TSelf>
{
    string Word { get; }

    static abstract TSelf Parse(string word);
}

public sealed class WordConverter<TWord> : JsonConverter<TWord> where TWord : IWord<TWord>
{
    public override TWord Read(ref Utf8JsonReader reader, Type typeToConvert, JsonSerializerOptions options)
        => reader.TokenType == JsonTokenType.String ? TWord.Parse(reader.GetString()!) : throw new JsonException();

    public override void Write(Utf8JsonWriter writer, TWord value, JsonSerializerOptions options) => writer.WriteStringValue(value.Word);
}

public sealed class CaseClassifier<T> : JsonTypeClassifierFactory<T>
{
    public override JsonTypeClassifier CreateJsonClassifier(JsonTypeClassifierContext context, JsonSerializerOptions options)
    {
        string tag = context.TypeDiscriminatorPropertyName!;
        Dictionary<string, Type> cases = context.DerivedTypes.Where(static derived => derived.TypeDiscriminator is string)
            .ToDictionary(static derived => (string)derived.TypeDiscriminator!, static derived => derived.DerivedType, StringComparer.Ordinal);
        Type unrecognized = context.DerivedTypes.Single(static derived => derived.TypeDiscriminator is null).DerivedType;
        return (ref Utf8JsonReader reader) =>
        {
            using JsonDocument document = JsonDocument.ParseValue(ref reader);
            return document.RootElement.TryGetProperty(tag, out JsonElement word) && word.ValueKind == JsonValueKind.String ? cases.GetValueOrDefault(word.GetString()!, unrecognized) : unrecognized;
        };
    }
}

public abstract class AlternativeClassifier<T> : JsonTypeClassifierFactory<T>
{
    protected abstract Type? Select(JsonElement value);

    protected static bool HasMember(JsonElement value, string name, string expected)
        => value.TryGetProperty(name, out JsonElement member) && member.GetRawText() == expected;

    protected static bool HasKind(JsonElement value, string name, JsonValueKind kind)
        => value.TryGetProperty(name, out JsonElement member) && (member.ValueKind == kind || kind is JsonValueKind.True && member.ValueKind is JsonValueKind.False);

    public override JsonTypeClassifier CreateJsonClassifier(JsonTypeClassifierContext context, JsonSerializerOptions options) => (ref Utf8JsonReader reader) =>
    {
        using JsonDocument document = JsonDocument.ParseValue(ref reader);
        return Select(document.RootElement);
    };
}
