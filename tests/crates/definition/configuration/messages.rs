use core::slice;
use std::path::Path;
use std::process::Command;

use rstest::rstest;
use serde_json::{Value, json};
use tempfile::TempDir;
use zirbana::app::App;
use zirbana_configuration::{Inputs, Language, Reader};

use super::{Failure, ROOT, build_dotnet, document, extension, run_command, write_csproj, write_files};

// --- [FIXTURES] ------------------------------------------------------------------------

fn run_consumer(app: &App, language: Language, consumer: &str) -> Result<Option<Value>, Failure> {
    let (project, root) = (TempDir::new()?, Path::new(ROOT));
    let files = Reader { path: "reader".into(), language, .. }.render(&document(slice::from_ref(app)), app, Inputs { .. }).map_err(|refusals| Failure::Refused(refusals.into()))?;
    write_files(project.path(), files.into_iter().filter(|(path, _)| path.file_prefix().is_some_and(|name| name.eq_ignore_ascii_case("messages"))).collect())?;
    let program = project.path().join("consumer").with_extension(extension(language));
    fs_err::write(&program, consumer)?;
    let printed = match language {
        Language::TypeScript | Language::JavaScript => {
            fs_err::write(project.path().join("tsconfig.json"), json!({ "extends": root.join("tests/fixtures/tsconfig.json") }).to_string())?;
            fs_err::write(project.path().join("package.json"), r#"{ "type": "module" }"#)?;
            return run_command(Command::new(root.join("node_modules/.bin/tsc")).arg("-p").arg(project.path())).map(|_| None);
        }
        Language::Python => {
            run_command(Command::new("ty").args(["check", "--project", ROOT, "--extra-search-path"]).arg(project.path()).arg(project.path()))?;
            run_command(Command::new("python3").arg("-B").arg(program))?
        }
        Language::CSharp => {
            let file = project.path().join("Events.csproj");
            write_csproj(&file, "Exe", "")?;
            run_command(&mut build_dotnet(&file)?)?
        }
        Language::Rust => {
            let dependencies = "[dependencies]\nserde = { version = \"1\", features = [\"derive\"] }\nserde_json = \"1\"\n";
            let manifest = format!("[workspace]\n\n[package]\nname = \"events\"\nedition = \"2024\"\n\n[[bin]]\nname = \"events\"\npath = \"consumer.rs\"\n\n{dependencies}");
            fs_err::write(project.path().join("Cargo.toml"), manifest)?;
            fs_err::copy(root.join("Cargo.lock"), project.path().join("Cargo.lock"))?;
            run_command(Command::new("cargo").args(["run", "--quiet", "--offline"]).current_dir(project.path()))?
        }
    };
    Ok(Some(zirbana::decoding::read(printed.as_bytes())?))
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::typescript(
    Language::TypeScript,
    r#"import type { AnyMessage, FoldersMessage, PaymentsMessage, PaymentsMessageMoved, PingMessage, ReceiptMessage } from "./messages.ts";

export const amount = (message: PaymentsMessage): number | bigint => message.type === "paid" ? message.amount : 0;
export const moved: PaymentsMessageMoved = { type: "moved", address: "here", visits: 3 };
export const folders: FoldersMessage = [[], [[]]];
export const receipts: readonly ReceiptMessage[] = [{ id: 7 }, null];
export const empty: readonly [PingMessage, AnyMessage] = [{}, { field: [7] }];
// @ts-expect-error
export const refunded: PaymentsMessage = { type: "refunded", amount: 7 };
// @ts-expect-error
export const closed: PingMessage = { field: 7 };
// @ts-expect-error
export const text: PingMessage = "text";
// @ts-expect-error
export const open: AnyMessage = "text";
"#
)]
#[case::python(
    Language::Python,
    r#"from json import dumps

from messages import FoldersMessage, PaymentsMessage, ReceiptMessage


def amount(message: PaymentsMessage) -> int:
    return message["amount"] if message["type"] == "paid" else message["visits"]


paid: PaymentsMessage = {"amount": 7, "method": "card", "type": "paid"}
moved: PaymentsMessage = {"type": "moved", "address": "here", "visits": 3}
folders: FoldersMessage = [[], [[]]]
receipt: ReceiptMessage = {"id": 7}
fee: PaymentsMessage = {"type": "paid", "amount": 7, "fee": 1}  # ty: ignore[invalid-assignment]
assert (amount(paid), amount(moved)) == (7, 3)
print(dumps([paid, moved, folders, receipt]))
"#
)]
#[case::csharp(
    Language::CSharp,
    r#"using System.Text.Json;
using Zirbana.EventsApp;

PaymentsMessage paid = JsonSerializer.Deserialize("""{ "amount": 7, "method": "card", "type": "paid" }""", MessagesJson.Default.PaymentsMessage)!;
PaymentsMessage moved = new PaymentsMessageMoved { Address = "here", Others = new Dictionary<string, long> { ["visits"] = 3 } };
long[] counts = [.. new[] { paid, moved }.Select(static message => message switch
{
    PaymentsMessagePaid { Method: PaymentsMessagePaidMethod.Card, Amount: var amount } => amount,
    PaymentsMessageMoved { Others: var others } => others["visits"],
    _ => 0,
})];
if (counts is not [7, 3]) throw new InvalidOperationException(string.Join(", ", counts));
FoldersMessage folders = [[], [[]]];
ReceiptMessageValue? receipt = new() { Id = 7 };
Console.Write($"[{JsonSerializer.Serialize(paid, MessagesJson.Default.PaymentsMessage)}, {JsonSerializer.Serialize(moved, MessagesJson.Default.PaymentsMessage)}, ");
Console.Write($"{JsonSerializer.Serialize(folders, MessagesJson.Default.FoldersMessage)}, {JsonSerializer.Serialize(receipt, MessagesJson.Default.ReceiptMessageValue)}]");
"#
)]
#[case::rust(
    Language::Rust,
    r##"mod messages;

use messages::{AmountsMessage, AmountsMessageItem, FoldersMessage, PaymentsMessage, PaymentsMessageMoved, PaymentsMessagePaid, PaymentsMessagePaidMethod, ReceiptMessage, ReceiptMessageValue};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let paid = serde_json::from_str::<PaymentsMessage>(r#"{ "amount": 7, "method": "card", "type": "paid" }"#)?;
    assert_eq!(paid, PaymentsMessage::Paid(PaymentsMessagePaid { amount: 7, method: Some(PaymentsMessagePaidMethod::Card) }));
    assert!(serde_json::from_str::<PaymentsMessage>(r#"{ "type": "paid", "amount": 7, "fee": 1 }"#).is_err());
    let moved = PaymentsMessage::Moved(PaymentsMessageMoved { address: Some("here".to_owned()), others: [("visits".to_owned(), 3)].into() });
    let amounts = serde_json::from_str::<AmountsMessage>("[1, 1.5]")?;
    assert_eq!(amounts, AmountsMessage(vec![AmountsMessageItem::Integer(1), AmountsMessageItem::Number(1.5)]));
    let folders = FoldersMessage(vec![FoldersMessage(Vec::new()), FoldersMessage(vec![FoldersMessage(Vec::new())])]);
    let receipt = ReceiptMessage(Some(ReceiptMessageValue { id: 7 }));
    println!("{}", serde_json::to_string(&(paid, moved, folders, receipt))?);
    Ok(())
}
"##
)]
fn a_payload_keeps_its_case_its_other_fields_and_its_depth(#[case] language: Language, #[case] consumer: &str) -> Result<(), Failure> {
    let method = json!({ "oneOf": [{ "const": "card", "description": "Card of the <customer>" }, { "const": "cash" }] });
    let paid = json!({
        "type": "object",
        "properties": { "type": { "const": "paid" }, "amount": { "type": "integer" }, "method": method },
        "required": ["type", "amount"],
        "additionalProperties": false
    });
    let moved = json!({
        "type": "object",
        "properties": { "type": { "const": "moved" }, "address": { "type": "string" } },
        "required": ["type"],
        "additionalProperties": { "type": "integer" }
    });
    let receipt = json!({ "type": "object", "properties": { "id": { "type": "integer" } }, "required": ["id"] });
    let events = serde_path_to_error::deserialize::<_, App>(json!({
        "id": "app:events",
        "source": { "node": { "path": "events" } },
        "resources": {
            "amounts": { "queue": { "message": { "type": "array", "items": { "anyOf": [{ "type": "number" }, { "type": "integer" }] } } } },
            "any": { "queue": { "message": { "type": "object", "properties": {} } } },
            "ping": { "queue": { "message": { "type": "object", "properties": {}, "additionalProperties": false } } },
            "folders": { "queue": { "message": { "type": "array", "items": { "$ref": "#" } } } },
            "payments": { "stream": { "message": { "$defs": { "Paid": paid }, "oneOf": [moved, { "$ref": "#/$defs/Paid" }] } } },
            "receipt": { "queue": { "message": { "oneOf": [receipt, { "type": "null" }] } } }
        }
    }))?;
    let expected = json!([{ "type": "paid", "amount": 7, "method": "card" }, { "type": "moved", "address": "here", "visits": 3 }, [[], [[]]], { "id": 7 }]);
    assert_eq!(run_consumer(&events, language, consumer)?.unwrap_or_else(|| expected.clone()), expected);
    Ok(())
}

#[rstest]
#[case::typescript(
    Language::TypeScript,
    r#"import type { DotnetMessage, InboxMessage, PydanticMessage, SchemarsMessage, ZodMessage } from "./messages.ts";

export const account = (message: SchemarsMessage | PydanticMessage | ZodMessage | NonNullable<DotnetMessage>): string => message.kind === "card" ? message.last4 : message.iban;
export const absent: DotnetMessage = null;
export const inbox: InboxMessage = { state: "held", at: [1, "a"], note: { any: true } };
export const id = (message: ZodMessage & { kind: "card" }): number => message.id;
// @ts-expect-error
export const cash: ZodMessage = { kind: "cash" };
// @ts-expect-error
export const untagged: PydanticMessage = { last4: "4242" };
// @ts-expect-error
export const short: InboxMessage = { state: "open", at: [1] };
"#
)]
#[case::python(
    Language::Python,
    r#"from json import dumps

from messages import DotnetMessage, InboxMessage, PydanticMessage, SchemarsMessage, ZodMessage


def account(message: SchemarsMessage | PydanticMessage) -> str:
    return message["last4"] if message["kind"] == "card" else message["iban"]


schemars: SchemarsMessage = {"kind": "card", "last4": "4242"}
pydantic: PydanticMessage = {"kind": "card", "last4": "4242"}
zod: ZodMessage = {"kind": "card", "last4": "4242", "id": 7}
dotnet: DotnetMessage = {"kind": "card", "last4": "4242"}
inbox: InboxMessage = {"state": "held", "at": [1, "a"]}
cash: ZodMessage = {"kind": "cash"}  # ty: ignore[invalid-assignment]
assert (account(schemars), account(pydantic)) == ("4242", "4242")
print(dumps([schemars, pydantic, zod, dotnet, inbox]))
"#
)]
#[case::csharp(
    Language::CSharp,
    r#"using System.Text.Json;
using Zirbana.CardsApp;

const string card = """{ "last4": "4242", "kind": "card" }""";
SchemarsMessage schemars = JsonSerializer.Deserialize(card, MessagesJson.Default.SchemarsMessage)!;
PydanticMessage pydantic = JsonSerializer.Deserialize(card, MessagesJson.Default.PydanticMessage)!;
DotnetMessageValue? dotnet = JsonSerializer.Deserialize(card, MessagesJson.Default.DotnetMessageValue);
ZodMessage zod = new ZodMessageCard { Last4 = "4242", Id = 7 };
if ((schemars, pydantic, dotnet) is not (SchemarsMessageCard { Last4: "4242" }, PydanticMessageCard { Last4: "4242" }, DotnetMessageValueCard { Last4: "4242" })) throw new InvalidOperationException();
InboxMessage inbox = JsonSerializer.Deserialize("""{ "state": "held", "at": [1, "a"], "added": 1 }""", MessagesJson.Default.InboxMessage)!;
string state = inbox.State switch
{
    InboxMessageState.Open => "open",
    InboxMessageState.Paid => "paid",
    InboxMessageState.Unrecognized(var word) => word,
    _ => "",
};
if (state is not "held") throw new InvalidOperationException(state);
Console.Write($"[{JsonSerializer.Serialize(schemars, MessagesJson.Default.SchemarsMessage)}, {JsonSerializer.Serialize(pydantic, MessagesJson.Default.PydanticMessage)}, ");
Console.Write($"{JsonSerializer.Serialize(zod, MessagesJson.Default.ZodMessage)}, {JsonSerializer.Serialize(dotnet, MessagesJson.Default.DotnetMessageValue)}, ");
Console.Write($"{JsonSerializer.Serialize(inbox, MessagesJson.Default.InboxMessage)}]");
"#
)]
#[case::rust(
    Language::Rust,
    r##"mod messages;

use messages::{DotnetMessage, DotnetMessageValue, DotnetMessageValueCard, InboxMessage, InboxMessageState};
use messages::{PydanticMessage, PydanticMessageCard, SchemarsMessage, SchemarsMessageCard, ZodMessage, ZodMessageCard};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let (card, last4) = (r#"{ "last4": "4242", "kind": "card" }"#, "4242".to_owned());
    let schemars = serde_json::from_str::<SchemarsMessage>(card)?;
    let pydantic = serde_json::from_str::<PydanticMessage>(card)?;
    let dotnet = serde_json::from_str::<DotnetMessage>(card)?;
    assert_eq!(schemars, SchemarsMessage::Card(SchemarsMessageCard { last4: last4.clone() }));
    assert_eq!(pydantic, PydanticMessage::Card(PydanticMessageCard { last4: last4.clone() }));
    assert_eq!(dotnet, DotnetMessage(Some(DotnetMessageValue::Card(DotnetMessageValueCard { last4: last4.clone() }))));
    let zod = ZodMessage::Card(ZodMessageCard { id: 7, last4 });
    assert!(serde_json::from_str::<ZodMessage>(r#"{ "kind": "cash" }"#).is_err());
    let inbox = serde_json::from_str::<InboxMessage>(r#"{ "state": "held", "at": [1, "a"], "added": 1 }"#)?;
    assert_eq!((&inbox.state, &inbox.at), (&InboxMessageState::Unrecognized("held".to_owned()), &Some((1, "a".to_owned()))));
    println!("{}", serde_json::to_string(&(schemars, pydantic, zod, dotnet, inbox))?);
    Ok(())
}
"##
)]
fn each_schema_tool_gives_a_tagged_union_and_a_receiver_takes_a_word_it_does_not_know(#[case] language: Language, #[case] consumer: &str) -> Result<(), Failure> {
    let text = json!({ "type": "string" });
    let record = |properties: Value, required: Value| json!({ "type": "object", "properties": properties, "required": required });
    let schemars = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema", "title": "Payment",
        "oneOf": [
            record(json!({ "kind": { "type": "string", "const": "card" }, "last4": text }), json!(["kind", "last4"])),
            record(json!({ "kind": { "type": "string", "const": "bank" }, "iban": text }), json!(["kind", "iban"]))
        ]
    });
    let pydantic = json!({
        "$defs": {
            "Card": record(json!({ "kind": { "const": "card", "default": "card", "type": "string" }, "last4": text }), json!(["last4"])),
            "Bank": record(json!({ "kind": { "const": "bank", "default": "bank", "type": "string" }, "iban": text }), json!(["iban"]))
        },
        "discriminator": { "mapping": { "bank": "#/$defs/Bank", "card": "#/$defs/Card" }, "propertyName": "kind" },
        "oneOf": [{ "$ref": "#/$defs/Card" }, { "$ref": "#/$defs/Bank" }]
    });
    let id = json!({ "type": "integer", "minimum": -9_007_199_254_740_991_i64, "maximum": 9_007_199_254_740_991_i64 });
    let zod = json!({ "oneOf": [
        { "type": "object", "properties": { "kind": { "const": "card" }, "last4": text, "id": id }, "required": ["kind", "last4", "id"], "additionalProperties": false },
        { "type": "object", "properties": { "kind": { "const": "bank" }, "iban": text }, "required": ["kind", "iban"], "additionalProperties": false }
    ] });
    let dotnet = json!({
        "type": ["object", "null"], "required": ["kind"],
        "anyOf": [
            { "properties": { "kind": { "const": "card" }, "last4": text }, "required": ["last4"] },
            { "properties": { "kind": { "const": "bank" }, "iban": { "$ref": "#/anyOf/0/properties/last4", "default": "" } }, "required": ["iban"] }
        ]
    });
    let place = json!({ "type": "array", "prefixItems": [{ "type": "integer" }, text], "minItems": 2, "maxItems": 2 });
    let inbox = record(json!({ "state": { "enum": ["open", "paid"] }, "at": place, "note": true }), json!(["state"]));
    let cards = serde_path_to_error::deserialize::<_, App>(json!({
        "id": "app:cards",
        "source": { "node": { "path": "cards" } },
        "resources": {
            "schemars": { "queue": { "message": schemars } },
            "pydantic": { "queue": { "message": pydantic } },
            "zod": { "queue": { "message": zod } },
            "dotnet": { "queue": { "message": dotnet } },
            "inbox": { "receive": { "queue": { "name": "inbox", "message": inbox } } }
        }
    }))?;
    let card = json!({ "kind": "card", "last4": "4242" });
    let expected = json!([card, card, { "kind": "card", "last4": "4242", "id": 7 }, card, { "state": "held", "at": [1, "a"] }]);
    assert_eq!(run_consumer(&cards, language, consumer)?.unwrap_or_else(|| expected.clone()), expected);
    Ok(())
}

#[rstest]
#[case::typescript(
    Language::TypeScript,
    r#"import type { EventsMessage, SentMessage } from "./messages.ts";

export const known: EventsMessage = {
    first: { kind: "card", last4: "4242" }, paid: { kind: "bank", last4: "11" }, effect: { Mail: { to: "a" } }, levels: { high: 7 }, status: { code: 2 }, amount: "0.10",
};
export const to = (message: EventsMessage): string => typeof message.effect === "object" ? message.effect.Mail.to : message.effect;
export const high = (message: EventsMessage): number | undefined => message.levels.high;
export const sent: SentMessage = { kind: "card", last4: "4242", size: 7 };
// @ts-expect-error
export const third: EventsMessage["status"] = { code: 3 };
// @ts-expect-error
export const both: EventsMessage["effect"] = { Mail: { to: "a" }, Fax: 1 };
"#
)]
#[case::python(
    Language::Python,
    r#"from json import dumps

from messages import EventsMessage, EventsMessageStatus, SentMessage

known: EventsMessage = {
    "first": {"kind": "card", "last4": "4242"}, "paid": {"kind": "bank", "last4": "11"}, "effect": {"Mail": {"to": "a"}},
    "levels": {"high": 7, "urgent": 9}, "status": {"code": 2}, "amount": "0.10",
}
last4: str = known["paid"]["last4"]
newer = {**known, "paid": {"kind": "cash", "last4": "", "bills": 3}, "effect": {"Fax": 1}, "amount": 0.5}
sent: SentMessage = {"kind": "card", "last4": "4242", "size": 7}
third: EventsMessageStatus = {"code": 3}  # ty: ignore[invalid-assignment]
assert last4 == "11"
print(dumps([known, newer, sent]))
"#
)]
#[case::csharp(
    Language::CSharp,
    r#"using System.Text.Json;
using Zirbana.ShapesApp;

EventsMessage Read(string paid, string effect, string amount) => JsonSerializer.Deserialize($$"""
{
    "first": { "kind": "card", "last4": "4242" }, "paid": {{paid}}, "effect": {{effect}},
    "levels": { "high": 7, "urgent": 9 }, "status": { "code": 2 }, "amount": {{amount}}
}
""", MessagesJson.Default.EventsMessage)!;
EventsMessage known = Read("""{ "last4": "11", "kind": "bank" }""", """{ "Mail": { "to": "a" } }""", "\"0.10\"");
if (known is not
    {
        First.Last4: "4242", Paid: EventsMessagePaidBank { Last4: "11" }, Effect: EventsMessageEffectMail { Mail.To: "a" },
        Status: EventsMessageStatusCode2, Amount: EventsMessageAmount.String { Value: "0.10" },
    }) throw new InvalidOperationException(known.ToString());
if (known.Levels[new EventsMessageLevel.High()] is not 7) throw new InvalidOperationException();
EventsMessage card = Read("""{ "kind": "card", "last4": "4242" }""", "\"None\"", "0.5");
if (card is not { Paid: EventsMessagePaid.Card { Value.Last4: "4242" }, Effect: EventsMessageEffect.Word, Amount: EventsMessageAmount.Number { Value: 0.5 } })
    throw new InvalidOperationException(card.ToString());
EventsMessage newer = Read("""{ "kind": "cash", "last4": "", "bills": 3 }""", """{ "Fax": 1 }""", "0.5");
if (newer is not { Paid: EventsMessagePaid.Unrecognized, Effect: EventsMessageEffect.Unrecognized }) throw new InvalidOperationException(newer.ToString());
SentMessage sent = new SentMessageCard { Last4 = "4242", Size = 7 };
Console.Write($"[{JsonSerializer.Serialize(known, MessagesJson.Default.EventsMessage)}, {JsonSerializer.Serialize(newer, MessagesJson.Default.EventsMessage)}, ");
Console.Write($"{JsonSerializer.Serialize(sent, MessagesJson.Default.SentMessage)}]");
"#
)]
#[case::rust(
    Language::Rust,
    r##"mod messages;

use messages::{EventsMessage, EventsMessageAmount, EventsMessageCard, EventsMessageCardKind, EventsMessageEffect, EventsMessageEffectMailFields, EventsMessageLevel};
use messages::{EventsMessagePaid, EventsMessagePaidBank, EventsMessagePaidBankKind, EventsMessageStatus, EventsMessageStatusCode2, SentMessage, SentMessageCard};

fn read(paid: &str, effect: &str, amount: &str) -> serde_json::Result<EventsMessage> {
    let (first, rest) = (r#""first": { "kind": "card", "last4": "4242" }"#, r#""levels": { "high": 7, "urgent": 9 }, "status": { "code": 2 }"#);
    serde_json::from_str(&format!(r#"{{ {first}, "paid": {paid}, "effect": {effect}, {rest}, "amount": {amount} }}"#))
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let known = read(r#"{ "last4": "11", "kind": "bank" }"#, r#"{ "Mail": { "to": "a" } }"#, r#""0.10""#)?;
    assert_eq!(known.paid, EventsMessagePaid::Bank(EventsMessagePaidBank { kind: EventsMessagePaidBankKind::Bank, last4: "11".to_owned() }));
    assert_eq!(known.effect, EventsMessageEffect::Mail(EventsMessageEffectMailFields { to: "a".to_owned() }));
    assert_eq!(known.levels, [(EventsMessageLevel::High, 7_u8), (EventsMessageLevel::Unrecognized("urgent".to_owned()), 9)].into());
    assert_eq!((&known.status, &known.amount), (&EventsMessageStatus::Code2(EventsMessageStatusCode2 { code: 2, note: None }), &EventsMessageAmount::String("0.10".to_owned())));
    let card = read(r#"{ "kind": "card", "last4": "4242" }"#, r#""None""#, "0.5")?;
    let first = EventsMessageCard { kind: EventsMessageCardKind::Card, last4: "4242".to_owned() };
    assert_eq!((card.paid, card.effect, card.amount), (EventsMessagePaid::Card(first), EventsMessageEffect::None, EventsMessageAmount::Number(0.5)));
    let newer = read(r#"{ "kind": "cash", "last4": "", "bills": 3 }"#, r#"{ "Fax": 1 }"#, "0.5")?;
    assert!(matches!((&newer.paid, &newer.effect), (EventsMessagePaid::Unrecognized(_), EventsMessageEffect::Unrecognized(_))));
    let sent = SentMessage::Card(SentMessageCard { last4: "4242".to_owned(), size: 7 });
    println!("{}", serde_json::to_string(&(known, newer, sent))?);
    Ok(())
}
"##
)]
fn a_receiver_tells_the_cases_of_a_union_apart_and_keeps_one_it_does_not_know(#[case] language: Language, #[case] consumer: &str) -> Result<(), Failure> {
    let text = json!({ "type": "string" });
    let record = |properties: Value, required: Value| json!({ "type": "object", "properties": properties, "required": required });
    let card = record(json!({ "kind": { "const": "card" }, "last4": text }), json!(["kind", "last4"]));
    let bank = record(json!({ "kind": { "const": "bank" }, "last4": text }), json!(["kind", "last4"]));
    let status = |code: u8| json!({ "allOf": [{ "type": "object", "properties": { "code": { "const": code }, "note": text } }, { "required": ["code"] }] });
    let mail = json!({ "type": "object", "properties": { "Mail": record(json!({ "to": text }), json!(["to"])) }, "required": ["Mail"], "additionalProperties": false });
    let octet = json!({ "type": "integer", "format": "uint8", "minimum": 0, "maximum": 255 });
    let events = json!({
        "$defs": { "Card": card, "Level": { "type": "string", "enum": ["low", "high"] } },
        "type": "object",
        "properties": {
            "first": { "$ref": "#/$defs/Card" },
            "paid": { "oneOf": [{ "$ref": "#/$defs/Card" }, bank] },
            "effect": { "oneOf": [{ "type": "string", "enum": ["None"] }, mail] },
            "levels": { "type": "object", "propertyNames": { "$ref": "#/$defs/Level" }, "additionalProperties": octet },
            "status": { "anyOf": [status(1), status(2)] },
            "amount": { "type": ["string", "number"], "pattern": "^-?\\d+(\\.\\d+)?$" }
        },
        "required": ["first", "paid", "effect", "levels", "status", "amount"]
    });
    let tagged = |kind: &str| json!({ "type": "object", "properties": { "kind": { "type": "string", "const": kind } }, "required": ["kind"], "$ref": "#/$defs/Card" });
    let sent = json!({ "$defs": { "Card": record(json!({ "last4": text, "size": octet }), json!(["last4", "size"])) }, "oneOf": [tagged("card"), tagged("copy")] });
    let shapes = serde_path_to_error::deserialize::<_, App>(json!({
        "id": "app:shapes",
        "source": { "node": { "path": "shapes" } },
        "resources": { "events": { "receive": { "queue": { "name": "events", "message": events } } }, "sent": { "queue": { "message": sent } } }
    }))?;
    let known = json!({
        "first": { "kind": "card", "last4": "4242" }, "paid": { "kind": "bank", "last4": "11" }, "effect": { "Mail": { "to": "a" } },
        "levels": { "high": 7, "urgent": 9 }, "status": { "code": 2 }, "amount": "0.10"
    });
    let changes = json!({ "paid": { "kind": "cash", "last4": "", "bills": 3 }, "effect": { "Fax": 1 }, "amount": 0.5 });
    let newer = [&known, &changes].into_iter().filter_map(Value::as_object).flatten().map(|(key, value)| (key.clone(), value.clone())).collect::<Value>();
    let expected = json!([known, newer, { "kind": "card", "last4": "4242", "size": 7 }]);
    assert_eq!(run_consumer(&shapes, language, consumer)?.unwrap_or_else(|| expected.clone()), expected);
    Ok(())
}
