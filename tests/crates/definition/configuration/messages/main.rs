use std::error::Error;

use serde_json::{from_str, to_string};

use crate::resources::messages::{
    AmountsMessage, AmountsMessageItem, DotnetMessage, DotnetMessageValue, DotnetMessageValueCard, FoldersMessage, InboxMessage, InboxMessageState, MovesMessage, MovesMessageMoved,
    MovesMessageMovedType, MovesMessageNode, PaymentsMessage, PaymentsMessageMoved, PaymentsMessagePaid, PaymentsMessagePaidMethod, PydanticMessage, PydanticMessageCard, ReceiptMessage,
    ReceiptMessageValue, ReceiptsMessage, ReceiptsMessageLinesItem, ReceiptsMessageState, SchemarsMessage, SchemarsMessageCard, SentMessage, SentMessageCard, ShapesMessage, ShapesMessageAmount,
    ShapesMessageCard, ShapesMessageCardKind, ShapesMessageCarriers, ShapesMessageEffect, ShapesMessageEffectMailFields, ShapesMessageLevel, ShapesMessagePaid, ShapesMessagePaidBank,
    ShapesMessagePaidBankKind, ShapesMessageStatus, ShapesMessageStatusCode2, ZodMessage, ZodMessageCard,
};

// --- [MODULES] -------------------------------------------------------------------------

mod resources;

// --- [VALUES] --------------------------------------------------------------------------

const CARD: &str = r#"{ "last4": "4242", "kind": "card" }"#;

// --- [OPERATIONS] ----------------------------------------------------------------------

fn node(label: &str) -> MovesMessageNode { MovesMessageNode { label: label.to_owned(), next: None, children: None } }
fn line(name: &str) -> ReceiptsMessageLinesItem { ReceiptsMessageLinesItem { name: name.to_owned(), none: None } }

fn read(paid: &str, effect: &str, amount: &str) -> serde_json::Result<ShapesMessage> {
    let (first, rest) = (format!(r#""first": {CARD}"#), r#""levels": { "high": 7, "urgent": 9 }, "status": { "code": 2 }"#);
    from_str(&format!(r#"{{ {first}, "paid": {paid}, "effect": {effect}, {rest}, "amount": {amount} }}"#))
}

// --- [ENTRY_POINTS] --------------------------------------------------------------------

fn main() -> Result<(), Box<dyn Error>> {
    let incoming = resources::INCOMING.read_from(|name| Some(if name.ends_with("_TLS") { "false" } else { name }.to_owned()))?;
    assert_eq!((incoming.name.as_str(), incoming.tls), ("ZIRBANA_INCOMING_NAME", false));

    let last4 = "4242".to_owned();
    let paid = from_str::<PaymentsMessage>(r#"{ "amount": 7, "method": "card", "type": "paid" }"#)?;
    assert_eq!(paid, PaymentsMessage::Paid(PaymentsMessagePaid { amount: 7, method: Some(PaymentsMessagePaidMethod::Card) }));
    assert!(from_str::<PaymentsMessage>(r#"{ "type": "paid", "amount": 7, "fee": 1 }"#).is_err());
    assert_eq!(from_str::<AmountsMessage>("[1, 1.5]")?, AmountsMessage(vec![AmountsMessageItem::Integer(1), AmountsMessageItem::Number(1.5)]));
    let (schemars, pydantic, dotnet) = (from_str::<SchemarsMessage>(CARD)?, from_str::<PydanticMessage>(CARD)?, from_str::<DotnetMessage>(CARD)?);
    assert_eq!(schemars, SchemarsMessage::Card(SchemarsMessageCard { last4: last4.clone() }));
    assert_eq!(pydantic, PydanticMessage::Card(PydanticMessageCard { last4: last4.clone() }));
    assert_eq!(dotnet, DotnetMessage(Some(DotnetMessageValue::Card(DotnetMessageValueCard { last4: last4.clone() }))));
    assert!(from_str::<ZodMessage>(r#"{ "kind": "cash" }"#).is_err());
    let inbox = from_str::<InboxMessage>(r#"{ "state": "held", "at": [1, "a"], "added": 1 }"#)?;
    assert_eq!((&inbox.state, &inbox.at), (&InboxMessageState::Unrecognized("held".to_owned()), &Some((1, "a".to_owned()))));

    let shapes = read(r#"{ "last4": "11", "kind": "bank" }"#, r#"{ "Mail": { "to": "a" } }"#, r#""0.10""#)?;
    assert_eq!(shapes.paid, ShapesMessagePaid::Bank(ShapesMessagePaidBank { kind: ShapesMessagePaidBankKind::Bank, last4: "11".to_owned() }));
    assert_eq!(shapes.effect, ShapesMessageEffect::Mail(ShapesMessageEffectMailFields { to: "a".to_owned() }));
    assert_eq!(shapes.levels, [(ShapesMessageLevel::High, 7_u8), (ShapesMessageLevel::Unrecognized("urgent".to_owned()), 9)].into());
    assert_eq!((&shapes.status, &shapes.amount), (&ShapesMessageStatus::Code2(ShapesMessageStatusCode2 { code: 2, note: None }), &ShapesMessageAmount::String("0.10".to_owned())));
    let card = read(CARD, r#""None""#, "0.5")?;
    let first = ShapesMessageCard { kind: ShapesMessageCardKind::Card, last4: last4.clone() };
    assert_eq!((card.paid, card.effect, card.amount), (ShapesMessagePaid::Card(first), ShapesMessageEffect::None, ShapesMessageAmount::Number(0.5)));
    let newer = read(r#"{ "kind": "cash", "last4": "", "bills": 3 }"#, r#"{ "Fax": 1 }"#, "0.5")?;
    assert!(matches!((&newer.paid, &newer.effect), (ShapesMessagePaid::Unrecognized(_), ShapesMessageEffect::Unrecognized(_))));
    assert_eq!(from_str::<ShapesMessageCarriers>(r#"["post"]"#)?, ShapesMessageCarriers::Array(vec!["post".to_owned()]));

    let lines = vec![ReceiptsMessageLinesItem { none: Some(false), ..line("pen") }, line("cup")];
    let receipts = ReceiptsMessage { id: 9_007_199_254_740_993, lines, state: ReceiptsMessageState::Open, amounts: None, ledger: None, note: None };
    let root = MovesMessageNode { next: Some(Box::new(node("b"))), children: Some(Vec::new()), ..node("a") };
    let moves = MovesMessage::Moved(MovesMessageMoved { r#type: MovesMessageMovedType::Moved, read_at: Some(1.5), to_string: None, root: Some(root), others: [("visits".to_owned(), 3)].into() });
    let written = (receipts, moves);
    assert_eq!(from_str::<(ReceiptsMessage, MovesMessage)>(&to_string(&written)?)?, written);
    let (receipts, moves) = written;
    let moved = PaymentsMessage::Moved(PaymentsMessageMoved { address: Some("here".to_owned()), others: [("visits".to_owned(), 3)].into() });
    let folders = FoldersMessage(vec![FoldersMessage(Vec::new()), FoldersMessage(vec![FoldersMessage(Vec::new())])]);
    let receipt = ReceiptMessage(Some(ReceiptMessageValue { id: 7 }));
    let zod = ZodMessage::Card(ZodMessageCard { id: 7, last4 });
    let sent = SentMessage::Card(SentMessageCard { last4: "4242".to_owned(), size: 7 });
    println!("{}", to_string(&(receipts, moves, paid, moved, folders, receipt, schemars, pydantic, zod, dotnet, inbox, shapes, newer, sent))?);
    Ok(())
}
