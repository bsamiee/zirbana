from json import dumps
from typing import Literal

from app_resources import get_incoming, get_origin, get_receipts, resources
from app_resources.messages import (
    DotnetMessage,
    FoldersMessage,
    InboxMessage,
    MovesMessageMoved,
    PaymentsMessage,
    PydanticMessage,
    ReceiptMessage,
    ReceiptsMessage,
    SchemarsMessage,
    SentMessage,
    ShapesMessage,
    ShapesMessageStatus,
    ZodMessage,
)
from psycopg import AsyncConnection
from zirbana.jobs import Job, send, work

# --- [CONNECTIONS] ----------------------------------------------------------------------


async def handle(job: Job[ReceiptsMessage]) -> None:
    first: str = job.payload["lines"][0]["name"]
    job.payload["total"]  # ty: ignore[invalid-typed-dict-key]


async def main(connection: AsyncConnection) -> None:
    sender: Literal["sender"] = get_receipts().role
    receiver: Literal["receiver"] = resources().incoming.role
    store: tuple[str, bool] = (get_incoming().store, get_receipts().tls)
    await send(connection, get_receipts(), receipts)
    await send(connection, get_origin(), None)
    await send(connection, get_receipts(), "pen")  # ty: ignore[no-matching-overload]
    await work(get_incoming(), handle)
    moves["root"]["next"]["name"]  # ty: ignore[invalid-typed-dict-key]


incoming = get_incoming({f"ZIRBANA_INCOMING_{name}": "false" for name in ("STORE", "URL", "POOL_URL", "NAME", "TLS")})
assert incoming.message is not None
assert incoming.message["required"] == ["id", "lines", "state"]

# --- [CASES] ----------------------------------------------------------------------------


def amount(message: PaymentsMessage) -> int:
    return message["amount"] if message["type"] == "paid" else message["visits"]


def account(message: SchemarsMessage | PydanticMessage) -> str:
    return message["last4"] if message["kind"] == "card" else message["iban"]


# --- [VALUES] ---------------------------------------------------------------------------

receipts: ReceiptsMessage = {"id": 9007199254740993, "state": "open", "lines": [{"name": "pen", "None": False}, {"name": "cup"}]}
moves: MovesMessageMoved = {"type": "moved", "read-at": 1.5, "root": {"label": "a", "next": {"label": "b"}, "children": []}}
label: str = moves["root"]["next"]["label"]
paid: PaymentsMessage = {"amount": 7, "method": "card", "type": "paid"}
moved: PaymentsMessage = {"type": "moved", "address": "here", "visits": 3}
folders: FoldersMessage = [[], [[]]]
receipt: ReceiptMessage = {"id": 7}
schemars: SchemarsMessage = {"kind": "card", "last4": "4242"}
pydantic: PydanticMessage = {"kind": "card", "last4": "4242"}
zod: ZodMessage = {"kind": "card", "last4": "4242", "id": 7}
dotnet: DotnetMessage = {"kind": "card", "last4": "4242"}
inbox: InboxMessage = {"state": "held", "at": [1, "a"]}
shapes: ShapesMessage = {
    "first": {"kind": "card", "last4": "4242"},
    "paid": {"kind": "bank", "last4": "11"},
    "effect": {"Mail": {"to": "a"}},
    "levels": {"high": 7, "urgent": 9},
    "status": {"code": 2},
    "amount": "0.10",
}
last4: str = shapes["paid"]["last4"]
newer = {**shapes, "paid": {"kind": "cash", "last4": "", "bills": 3}, "effect": {"Fax": 1}, "amount": 0.5}
sent: SentMessage = {"kind": "card", "last4": "4242", "size": 7}
assert (amount(paid), amount(moved), account(schemars), account(pydantic), label, last4) == (7, 3, "4242", "4242", "b", "11")
print(dumps([receipts, {**moves, "visits": 3}, paid, moved, folders, receipt, schemars, pydantic, zod, dotnet, inbox, shapes, newer, sent]))

# --- [REFUSALS] -------------------------------------------------------------------------

fee: PaymentsMessage = {"type": "paid", "amount": 7, "fee": 1}  # ty: ignore[invalid-assignment]
cash: ZodMessage = {"kind": "cash"}  # ty: ignore[invalid-assignment]
third: ShapesMessageStatus = {"code": 3}  # ty: ignore[invalid-assignment]
