using System.Text.Json;
using Zirbana;
using Zirbana.ShopApp;

// --- [CONNECTIONS] ---------------------------------------------------------------------

Func<string, string?> variables = static name => name.EndsWith("_TLS", StringComparison.Ordinal) ? "false" : name;
QueueReceiverConnection<ReceiptsMessage> incoming = Resources.Incoming.Read(variables);
QueueConnection<string?> origin = Resources.Origin.Read(variables);
if ((incoming.Name, origin.Name) is not ("ZIRBANA_INCOMING_NAME", "ZIRBANA_ORIGIN_NAME")) throw new InvalidOperationException($"{incoming.Name}, {origin.Name}");

// --- [VALUES] --------------------------------------------------------------------------

const string Card = """{ "last4": "4242", "kind": "card" }""";
ReceiptsMessage receipts = new() { Id = 9007199254740993, State = ReceiptsMessageState.Open, Lines = [new() { Name = "pen", None = false }, new() { Name = "cup" }] };
MovesMessageMoved moves = new() { ReadAt = 1.5, Root = new() { Label = "a", Next = new() { Label = "b" }, Children = [] }, Others = new Dictionary<string, long> { ["visits"] = 3 } };
PaymentsMessage paid = JsonSerializer.Deserialize("""{ "amount": 7, "method": "card", "type": "paid" }""", MessagesJson.Default.PaymentsMessage)!;
PaymentsMessage moved = new PaymentsMessageMoved { Address = "here", Others = new Dictionary<string, long> { ["visits"] = 3 } };
FoldersMessage folders = [[], [[]]];
ReceiptMessageValue receipt = new() { Id = 7 };
SchemarsMessage schemars = JsonSerializer.Deserialize(Card, MessagesJson.Default.SchemarsMessage)!;
PydanticMessage pydantic = JsonSerializer.Deserialize(Card, MessagesJson.Default.PydanticMessage)!;
ZodMessage zod = new ZodMessageCard { Last4 = "4242", Id = 7 };
DotnetMessageValue dotnet = JsonSerializer.Deserialize(Card, MessagesJson.Default.DotnetMessageValue)!;
InboxMessage inbox = JsonSerializer.Deserialize("""{ "state": "held", "at": [1, "a"], "added": 1 }""", MessagesJson.Default.InboxMessage)!;
ShapesMessage shapes = Read("""{ "last4": "11", "kind": "bank" }""", """{ "Mail": { "to": "a" } }""", "\"0.10\"");
ShapesMessage newer = Read("""{ "kind": "cash", "last4": "", "bills": 3 }""", """{ "Fax": 1 }""", "0.5");
SentMessage sent = new SentMessageCard { Last4 = "4242", Size = 7 };

// --- [CASES] ---------------------------------------------------------------------------

Expect(new[] { paid, moved }.Select(static message => message switch
{
    PaymentsMessagePaid { Method: PaymentsMessagePaidMethod.Card, Amount: var amount } => amount,
    PaymentsMessageMoved { Others: var others } => others["visits"],
    _ => 0,
}).SequenceEqual([7, 3]), "payments");
Expect((schemars, pydantic, dotnet) is (SchemarsMessageCard { Last4: "4242" }, PydanticMessageCard { Last4: "4242" }, DotnetMessageValueCard { Last4: "4242" }), "cards");
Expect(inbox.State is InboxMessageState.Unrecognized("held"), "a word the receiver does not know");
Expect(shapes is
{
    First.Last4: "4242", Paid: ShapesMessagePaidBank { Last4: "11" }, Effect: ShapesMessageEffectMail { Mail.To: "a" },
    Status: ShapesMessageStatusCode2, Amount: ShapesMessageAmount.String { Value: "0.10" },
} && shapes.Levels[new ShapesMessageLevel.High()] is 7, "shapes");
Expect(Read(Card, "\"None\"", "0.5") is { Paid: ShapesMessagePaid.Card { Value.Last4: "4242" }, Effect: ShapesMessageEffect.Word, Amount: ShapesMessageAmount.Number { Value: 0.5 } }, "a shared card");
Expect(newer is { Paid: ShapesMessagePaid.Unrecognized, Effect: ShapesMessageEffect.Unrecognized }, "cases the receiver does not know");

// --- [OUTPUT] --------------------------------------------------------------------------

string[] written =
[
    JsonSerializer.Serialize(receipts, MessagesJson.Default.ReceiptsMessage), JsonSerializer.Serialize(moves), JsonSerializer.Serialize(paid, MessagesJson.Default.PaymentsMessage),
    JsonSerializer.Serialize(moved, MessagesJson.Default.PaymentsMessage), JsonSerializer.Serialize(folders, MessagesJson.Default.FoldersMessage), JsonSerializer.Serialize(receipt, MessagesJson.Default.ReceiptMessageValue),
    JsonSerializer.Serialize(schemars, MessagesJson.Default.SchemarsMessage), JsonSerializer.Serialize(pydantic, MessagesJson.Default.PydanticMessage), JsonSerializer.Serialize(zod, MessagesJson.Default.ZodMessage),
    JsonSerializer.Serialize(dotnet, MessagesJson.Default.DotnetMessageValue), JsonSerializer.Serialize(inbox, MessagesJson.Default.InboxMessage), JsonSerializer.Serialize(shapes, MessagesJson.Default.ShapesMessage),
    JsonSerializer.Serialize(newer, MessagesJson.Default.ShapesMessage), JsonSerializer.Serialize(sent, MessagesJson.Default.SentMessage),
];
Console.Write($"[{string.Join(", ", written)}]");

static ShapesMessage Read(string paid, string effect, string amount) => JsonSerializer.Deserialize($$"""
{
    "first": { "kind": "card", "last4": "4242" }, "paid": {{paid}}, "effect": {{effect}},
    "levels": { "high": 7, "urgent": 9 }, "status": { "code": 2 }, "amount": {{amount}}
}
""", MessagesJson.Default.ShapesMessage)!;

static void Expect(bool isExpected, string subject)
{
    if (!isExpected) throw new InvalidOperationException(subject);
}
