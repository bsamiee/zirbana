file static class JsonExtensions
{
    internal static T Read<T>(this JsonElement value, JsonSerializerOptions options) => value.Deserialize((JsonTypeInfo<T>)options.GetTypeInfo(typeof(T)))!;

    internal static bool TryRead<T>(this JsonElement value, JsonSerializerOptions options, [System.Diagnostics.CodeAnalysis.NotNullWhen(true)] out T? known)
    {
        try
        {
            known = value.Read<T>(options);
            return known is not null;
        }
        catch (JsonException)
        {
            known = default;
            return false;
        }
    }

    internal static void Write<T>(this Utf8JsonWriter writer, T value, JsonSerializerOptions options) => JsonSerializer.Serialize(writer, value, (JsonTypeInfo<T>)options.GetTypeInfo(typeof(T)));

    internal static IReadOnlyDictionary<string, T> Read<T>(this Dictionary<string, JsonElement> fields) =>
        fields.ToDictionary(static field => field.Key, static field => field.Value.Read<T>(MessagesJson.Default.Options));

    internal static Dictionary<string, JsonElement> Write<T>(this IReadOnlyDictionary<string, T> fields) =>
        fields.ToDictionary(static field => field.Key, static field => JsonSerializer.SerializeToElement(field.Value, (JsonTypeInfo<T>)MessagesJson.Default.Options.GetTypeInfo(typeof(T))));

    internal static bool IsInteger(this JsonElement value) => value.ValueKind is JsonValueKind.Number && (value.TryGetInt64(out _) || value.TryGetUInt64(out _));

    internal static bool HasItems(this JsonElement value, int count) => value.ValueKind is JsonValueKind.Array && value.GetArrayLength() == count;

    internal static bool Has(this JsonElement value, params string[] properties) => value.ValueKind is JsonValueKind.Object && properties.Any(property => value.TryGetProperty(property, out _));

    internal static object? Constant(this JsonElement value, string property) =>
        value.ValueKind is JsonValueKind.Object && value.TryGetProperty(property, out JsonElement constant)
            ? constant.ValueKind switch
            {
                JsonValueKind.String => constant.GetString(),
                JsonValueKind.Number when constant.TryGetInt64(out long number) => number,
                JsonValueKind.Number when constant.TryGetUInt64(out ulong number) => number,
                JsonValueKind.True => true,
                JsonValueKind.False => false,
                _ => null,
            }
            : null;
}
