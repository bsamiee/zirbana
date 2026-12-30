using System.Collections.Concurrent;
using Corvus.Text.Json;
using Corvus.Text.Json.RuntimeEvaluator;

namespace Zirbana;

// --- [OPERATIONS] ----------------------------------------------------------------------

internal static class MessageSchema
{
    private static readonly ConcurrentDictionary<string, JsonSchemaEvaluator> Evaluators = new(StringComparer.Ordinal);

    private static readonly JsonSchemaEvaluatorOptions Options = new() { AssertFormat = false, CodeGeneration = JsonSchemaCodeGeneration.Disabled };

    internal static string? Mismatch(string message, string payload)
    {
        JsonSchemaEvaluator evaluator = Evaluators.GetOrAdd(message, static schema => JsonSchemaEvaluator.Compile(schema, Options));
        try
        {
            using ParsedJsonDocument<JsonElement> document = ParsedJsonDocument<JsonElement>.Parse(payload, new JsonDocumentOptions { MaxDepth = Payloads.MaxDepth });
            return Mismatch(evaluator, document.RootElement);
        }
        catch (JsonException unread)
        {
            return $"payload: {unread.Message}";
        }
    }

    private static string? Mismatch(JsonSchemaEvaluator evaluator, JsonElement value)
    {
        if (evaluator.Evaluate(value)) return null;
        using JsonSchemaResultsCollector results = JsonSchemaResultsCollector.Create(JsonSchemaResultsLevel.Detailed);
        evaluator.Evaluate(value, results);
        JsonSchemaResultsCollector.Result deepest = results.EnumerateResults().Where(static result => !result.IsMatch).MaxBy(static result => result.EvaluationLocation.Length);
        return $"payload{deepest.GetDocumentEvaluationLocationText()}: {deepest.GetMessageText()} ({deepest.GetSchemaEvaluationLocationText()})";
    }
}
