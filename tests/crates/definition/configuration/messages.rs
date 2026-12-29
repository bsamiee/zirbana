use core::slice;
use std::path::Path;
use std::process::Command;

use rstest::rstest;
use serde_json::{Value, json};
use tempfile::TempDir;
use zirbana::app::App;
use zirbana_configuration::{Reader, Target};

use super::{Failure, ROOT, build_dotnet, document, extension, run_command, write_csproj, write_files};

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::typescript(
    Target::TypeScript,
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
    Target::Python,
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
    Target::CSharp,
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
    Target::Rust,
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
fn a_payload_keeps_its_case_its_other_fields_and_its_depth(#[case] target: Target, #[case] consumer: &str) -> Result<(), Failure> {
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
    let (project, root) = (TempDir::new()?, Path::new(ROOT));
    let files = Reader { path: "reader".into(), target, .. }.render(&document(slice::from_ref(&events)), &events);
    write_files(project.path(), files.into_iter().filter(|(path, _)| path.file_prefix().is_some_and(|name| name.eq_ignore_ascii_case("messages"))).collect())?;
    let program = project.path().join("consumer").with_extension(extension(target));
    fs_err::write(&program, consumer)?;
    let printed = match target {
        Target::TypeScript | Target::JavaScript => {
            fs_err::write(project.path().join("tsconfig.json"), json!({ "extends": root.join("tests/fixtures/tsconfig.json") }).to_string())?;
            fs_err::write(project.path().join("package.json"), r#"{ "type": "module" }"#)?;
            return run_command(Command::new(root.join("node_modules/.bin/tsc")).arg("-p").arg(project.path())).map(drop);
        }
        Target::Python => {
            run_command(Command::new("ty").args(["check", "--project", ROOT, "--extra-search-path"]).arg(project.path()).arg(project.path()))?;
            run_command(Command::new("python3").arg("-B").arg(program))?
        }
        Target::CSharp => {
            let file = project.path().join("Events.csproj");
            write_csproj(&file, "Exe", "")?;
            run_command(&mut build_dotnet(&file)?)?
        }
        Target::Rust => {
            let dependencies = "[dependencies]\nserde = { version = \"1\", features = [\"derive\"] }\nserde_json = \"1\"\n";
            let manifest = format!("[workspace]\n\n[package]\nname = \"events\"\nedition = \"2024\"\n\n[[bin]]\nname = \"events\"\npath = \"consumer.rs\"\n\n{dependencies}");
            fs_err::write(project.path().join("Cargo.toml"), manifest)?;
            fs_err::copy(root.join("Cargo.lock"), project.path().join("Cargo.lock"))?;
            run_command(Command::new("cargo").args(["run", "--quiet", "--offline"]).current_dir(project.path()))?
        }
    };
    let expected = json!([{ "type": "paid", "amount": 7, "method": "card" }, { "type": "moved", "address": "here", "visits": 3 }, [[], [[]]], { "id": 7 }]);
    assert_eq!(zirbana::decoding::read::<Value>(printed.as_bytes())?, expected);
    Ok(())
}
