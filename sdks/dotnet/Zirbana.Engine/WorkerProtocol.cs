using System.Diagnostics.CodeAnalysis;
using System.Globalization;
using System.Text.Json;
using System.Text.Json.Serialization;

namespace Zirbana;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [REQUESTS]

[JsonUnion(TypeClassifier = typeof(JsonUnionTypeStructuralClassifier))]
internal union WorkerRequest(WorkerSignal, WorkerOpening, CallRequest, EndRequest, CompleteRequest);

[JsonConverter(typeof(JsonStringEnumConverter<WorkerSignal>))]
internal enum WorkerSignal
{
    [JsonStringEnumMemberName("shutdown")]
    Shutdown,
}

internal sealed record WorkerOpening(string Protocol, WorkerSource Source, ushort Slots, WorkerSettings Worker);

internal sealed record WorkerSource(string Url, string PoolUrl, string Name, ConsumerGroup? Group = null);

internal sealed record ConsumerGroup(string Name, GroupPosition From);

[JsonUnion(TypeClassifier = typeof(JsonUnionTypeStructuralClassifier))]
internal union GroupPosition(PositionWord, PositionOffset);

[JsonConverter(typeof(JsonStringEnumConverter<PositionWord>))]
internal enum PositionWord
{
    [JsonStringEnumMemberName("start")]
    Start,
    [JsonStringEnumMemberName("end")]
    End,
}

internal sealed record PositionOffset(long At);

internal sealed record WorkerSettings(JsonElement? Message, TimeSpan? Timeout, TimeSpan? GracePeriod, RetryPolicy Retry, string? Version, IReadOnlyList<Schedule>? Schedules);

internal sealed record CallRequest(Call Call);

internal sealed record Call(string Delivery, int Request, CallAction Action);

internal sealed record EndRequest(CallEnd End);

internal sealed record CallEnd(string Delivery, int Request, CallFailure? Failure = null);

internal sealed record CallFailure(string Reason, string? Code = null);

internal sealed record CompleteRequest(Completion Complete);

internal sealed record Completion(string Delivery, Settlement Outcome);

// --- [ACTIONS]

[JsonUnion(TypeClassifier = typeof(JsonUnionTypeStructuralClassifier))]
internal union CallAction(ActionWord, OpenAction, RecordAction);

[JsonConverter(typeof(JsonStringEnumConverter<ActionWord>))]
internal enum ActionWord
{
    [JsonStringEnumMemberName("prepare")]
    Prepare,
    [JsonStringEnumMemberName("read")]
    Read,
}

internal sealed record OpenAction(Opening Open);

internal sealed record Opening(WorkflowOperation Operation, int? Within = null);

internal sealed record RecordAction(Recording Record);

internal sealed record Recording(JsonElement? Result = null, string? Receipt = null);

[JsonUnion(TypeClassifier = typeof(JsonUnionTypeStructuralClassifier))]
internal union WorkflowOperation(OperationWord, StepOperation, EffectOperation, SleepOperation, WaitOperation);

[JsonConverter(typeof(JsonStringEnumConverter<OperationWord>))]
internal enum OperationWord
{
    [JsonStringEnumMemberName("completion")]
    Completion,
}

internal sealed record StepOperation(OperationName Step);

internal sealed record EffectOperation(OperationName Effect);

internal sealed record OperationName(string Name);

internal sealed record SleepOperation(Pause Sleep);

internal sealed record Pause(TimeSpan Duration);

internal sealed record WaitOperation(SignalWait Wait);

internal sealed record SignalWait(string Name, TimeSpan Timeout);

[JsonUnion(TypeClassifier = typeof(JsonUnionTypeStructuralClassifier))]
internal union Settlement(SettlementWord, FailedSettlement, RetrySettlement);

[JsonConverter(typeof(JsonStringEnumConverter<SettlementWord>))]
internal enum SettlementWord
{
    [JsonStringEnumMemberName("completed")]
    Completed,
}

internal sealed record FailedSettlement(FailureReason Failed);

internal sealed record FailureReason(string? Reason = null);

internal sealed record RetrySettlement(RetryRequest Retry);

internal sealed record RetryRequest(TimeSpan? Delay = null, string? Reason = null);

// --- [EVENTS]

[JsonUnion(TypeClassifier = typeof(JsonUnionTypeStructuralClassifier))]
internal union WorkerEvent(WorkerSignal, WorkEvent, AnswerEvent, RefusedEvent, CancelEvent, RevokeEvent);

internal sealed record WorkEvent(Delivery Work);

internal sealed record Delivery(
    string Id, [property: JsonPropertyName("delivery")] string Token, int Attempt, DateTimeOffset Enqueued, IReadOnlyDictionary<string, string> Headers, JsonElement Payload, long? Position = null)
{
    internal Job<TMessage> Open<TMessage>(TMessage payload, JobAttempt attempt) => new(Id, Attempt, Enqueued, Headers, payload, Position) { Workflow = attempt };
}

internal sealed record AnswerEvent(Reply Answer);

internal sealed record Reply(string Delivery, int Request, Answer Value);

[JsonUnion(TypeClassifier = typeof(JsonUnionTypeStructuralClassifier))]
internal union Answer(OpenedAnswer, RecordedAnswer);

internal sealed record OpenedAnswer(Reservation Opened);

internal sealed record Reservation(string Key, bool Unknown, string? Receipt = null);

internal sealed record RecordedAnswer(JsonElement Recorded);

internal sealed record RefusedEvent(Refusal Refused);

internal sealed record Refusal(string Delivery, int Request, string Reason);

internal sealed record CancelEvent(Ending Cancel);

internal sealed record RevokeEvent(Ending Revoke);

internal sealed record Ending(string Delivery);

// --- [ENCODING]

internal sealed class MicrosecondsConverter : JsonConverter<TimeSpan>
{
    public override TimeSpan Read(ref Utf8JsonReader reader, Type typeToConvert, JsonSerializerOptions options) => throw new NotSupportedException();

    public override void Write(Utf8JsonWriter writer, TimeSpan value, JsonSerializerOptions options) =>
        writer.WriteStringValue(string.Create(CultureInfo.InvariantCulture, $"{value.Ticks / TimeSpan.TicksPerMicrosecond}us"));
}

[JsonSourceGenerationOptions(
    PropertyNamingPolicy = JsonKnownNamingPolicy.SnakeCaseLower,
    DefaultIgnoreCondition = JsonIgnoreCondition.WhenWritingNull,
    RespectNullableAnnotations = true,
    RespectRequiredConstructorParameters = true,
    MaxDepth = int.MaxValue,
    Converters = [typeof(MicrosecondsConverter)])]
[JsonSerializable(typeof(WorkerRequest))]
[JsonSerializable(typeof(WorkerEvent))]
internal sealed partial class WorkerJson : JsonSerializerContext;

internal sealed class Payloads
{
    internal static readonly JsonElement Null = JsonElement.Parse("null");
    private readonly JsonSerializerOptions _options;

    [UnconditionalSuppressMessage("Trimming", "IL2026", Justification = "A trimmed app reads types from the resolver of its options alone, and any other type is refused by name")]
    [UnconditionalSuppressMessage("AOT", "IL3050", Justification = "An app compiled ahead of time reads types from the resolver of its options alone, and any other type is refused by name")]
    internal Payloads(JsonSerializerOptions? options)
    {
        _options = new(options ?? JsonSerializerOptions.Default) { AllowOutOfOrderMetadataProperties = true };
        _options.MakeReadOnly(populateMissingResolver: true);
    }

    internal JsonElement Write<TValue>(TValue value) => value is JsonElement element ? element : JsonSerializer.SerializeToElement(value, _options.GetTypeInfo<TValue>());

    internal TValue Read<TValue>(JsonElement element) => element is TValue value ? value : element.Deserialize(_options.GetTypeInfo<TValue>())!;
}
