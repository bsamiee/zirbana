using System.Globalization;
using System.Numerics;
using System.Text.Json;

namespace Zirbana;

// --- [OPERATIONS] ----------------------------------------------------------------------

internal static class MessageSchema
{
    internal static string? Mismatch(string message, string payload)
    {
        JsonElement schema = JsonElement.Parse(message);
        return Mismatch(schema, schema, JsonElement.Parse(payload, new() { MaxDepth = int.MaxValue }), "payload");
    }

    private static string? Mismatch(JsonElement message, JsonElement schema, JsonElement value, string path)
    {
        if (schema.TryGetProperty("$ref", out JsonElement reference)) return Mismatch(message, Definition(message, reference.GetString()!), value, path);
        if (schema.TryGetProperty("enum", out JsonElement constants))
        {
            bool isKnown = constants.EnumerateArray().Any(constant => JsonElement.DeepEquals(constant, value));
            return isKnown ? null : $"{path}: expected {string.Join(" or ", constants.EnumerateArray().Select(static constant => constant.GetRawText()))}";
        }

        bool isExclusive = schema.TryGetProperty("oneOf", out JsonElement alternatives);
        if (isExclusive || schema.TryGetProperty("anyOf", out alternatives))
        {
            int fitting = alternatives.EnumerateArray().Count(alternative => Mismatch(message, alternative, value, path) is null);
            return fitting is 0 ? $"{path}: matches none of its declared types"
                : isExclusive && fitting > 1 ? $"{path}: matches more than one of its declared types"
                : null;
        }

        (string expected, string found) = (schema.GetProperty("type").GetString()!, TypeOf(value));
        if (found != expected && (found, expected) is not ("integer", "number")) return $"{path}: expected {expected}, found {found}";
        return expected switch
        {
            "array" => value.EnumerateArray().Select((item, index) => Mismatch(message, schema.GetProperty("items"), item, $"{path}/{index}")).FirstOrDefault(static refusal => refusal is not null),
            "object" => MismatchedField(message, schema, value, path),
            _ => null,
        };
    }

    private static string? MismatchedField(JsonElement message, JsonElement schema, JsonElement value, string path)
    {
        string? absent = schema.GetProperty("required").EnumerateArray().Select(static name => name.GetString()!).FirstOrDefault(name => !value.TryGetProperty(name, out _));
        if (absent is not null) return $"{path}: lacks the field {absent}";
        JsonElement properties = schema.GetProperty("properties");
        return value.EnumerateObject().Select(field =>
            !properties.TryGetProperty(field.Name, out JsonElement declared) && !schema.TryGetProperty("additionalProperties", out declared) ? null
                : declared.ValueKind is JsonValueKind.False ? $"{path}: has an unknown field {field.Name}"
                : Mismatch(message, declared, field.Value, $"{path}/{field.Name.Replace("~", "~0", StringComparison.Ordinal).Replace("/", "~1", StringComparison.Ordinal)}"))
            .FirstOrDefault(static refusal => refusal is not null);
    }

    private static JsonElement Definition(JsonElement message, string reference) => reference is "#"
        ? message
        : message.GetProperty("$defs").GetProperty(reference["#/$defs/".Length..].Replace("~1", "/", StringComparison.Ordinal).Replace("~0", "~", StringComparison.Ordinal));

    private static string TypeOf(JsonElement value) => value.ValueKind switch
    {
        JsonValueKind.Null => "null",
        JsonValueKind.True or JsonValueKind.False => "boolean",
        JsonValueKind.Number => IsWhole(value.GetRawText()) ? "integer" : "number",
        JsonValueKind.String => "string",
        JsonValueKind.Array => "array",
        _ => "object",
    };

    private static bool IsWhole(string number)
    {
        string[] parts = number.TrimStart('-').Split('e', 'E');
        int places = parts[0].Split('.')[0].Length;
        int last = parts[0].Replace(".", "", StringComparison.Ordinal).AsSpan().LastIndexOfAnyExcept('0');
        BigInteger exponent = parts.Length is 1 ? 0 : BigInteger.Parse(parts[1], NumberStyles.AllowLeadingSign, CultureInfo.InvariantCulture);
        return last < 0 || places + exponent > last;
    }
}
