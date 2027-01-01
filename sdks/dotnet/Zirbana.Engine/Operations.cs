using System.Text.Json;
using System.Text.Json.Serialization;
using System.Text.Json.Serialization.Metadata;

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

    public override TWord ReadAsPropertyName(ref Utf8JsonReader reader, Type typeToConvert, JsonSerializerOptions options) => TWord.Parse(reader.GetString()!);

    public override void WriteAsPropertyName(Utf8JsonWriter writer, TWord value, JsonSerializerOptions options) => writer.WritePropertyName(value.Word);
}

public sealed class CaseClassifier : JsonTypeClassifierFactory
{
    public override bool CanClassify(JsonTypeClassifierContext context) => true;

    public override JsonTypeClassifier CreateJsonClassifier(JsonTypeClassifierContext context, JsonSerializerOptions options)
    {
        Func<JsonElement, Type?> select = context.TypeDiscriminatorPropertyName is { } tag
            ? value => context.DerivedTypes.FirstOrDefault(known => IsTagged(value, tag, known)).DerivedType
            : value => context.UnionCases.FirstOrDefault(known => Admits(known.CaseType, value, options))?.CaseType;
        return (ref Utf8JsonReader reader) =>
        {
            using JsonDocument document = JsonDocument.ParseValue(ref reader);
            return select(document.RootElement);
        };
    }

    private static bool Admits(Type type, JsonElement value, JsonSerializerOptions options)
    {
        JsonTypeInfo contract = options.GetTypeInfo(Nullable.GetUnderlyingType(type) ?? type);
        return (contract.Kind, value.ValueKind) switch
        {
            _ when contract.Type == typeof(JsonElement) => true,
            (JsonTypeInfoKind.Union, _) => contract.UnionCases.Any(known => Admits(known.CaseType, value, options)),
            (JsonTypeInfoKind.Enumerable, JsonValueKind.Array) or (JsonTypeInfoKind.Dictionary, JsonValueKind.Object) => true,
            (JsonTypeInfoKind.Object, JsonValueKind.Object) when contract.PolymorphismOptions is { } tagged => tagged.DerivedTypes.Any(known => IsTagged(value, tagged.TypeDiscriminatorPropertyName, known)),
            (JsonTypeInfoKind.Object, JsonValueKind.Object) => contract.Properties.All(property => !property.IsRequired || value.TryGetProperty(property.Name, out JsonElement part)
                && (Admits(property.PropertyType, part, options) || (part.ValueKind is JsonValueKind.Null && property.IsSetNullable))),
            (JsonTypeInfoKind.None, JsonValueKind.True or JsonValueKind.False) => contract.Type == typeof(bool),
            (JsonTypeInfoKind.None, JsonValueKind.Number) => contract.Type == typeof(double)
                || (contract.Type.IsPrimitive && contract.Type != typeof(bool) && (value.TryGetInt64(out _) || value.TryGetUInt64(out _))),
            (JsonTypeInfoKind.None, JsonValueKind.String) when contract.Type.IsEnum => Enum.GetValuesAsUnderlyingType(contract.Type).Cast<object>()
                .Any(word => value.ValueEquals(JsonSerializer.SerializeToElement(Enum.ToObject(contract.Type, word), contract).GetString())),
            (JsonTypeInfoKind.None, JsonValueKind.Array or JsonValueKind.String) => !contract.Type.IsPrimitive
                && (value.ValueKind is JsonValueKind.Array) == (contract.Type is { IsClass: true, IsAbstract: false } && contract.Type != typeof(string)),
            _ => false,
        };
    }

    private static bool IsTagged(JsonElement value, string tag, JsonDerivedType known)
        => known.TypeDiscriminator is not string word || (value.TryGetProperty(tag, out JsonElement stated) && stated.ValueKind is JsonValueKind.String && stated.ValueEquals(word));
}
