import asyncio
from contextlib import closing
from functools import partial
import inspect
import io
import os
import pickle
from typing import assert_type, Protocol
from unittest.mock import create_autospec
import httpx2
from pytest import raises
from app_resources.clients import File, UndocumentedAnswerError, UnrecognizedEvent
from app_resources.clients.orders import (
    AsyncOrdersClient,
    CancelOrderDefaultError,
    CreateOrderAccepted,
    CreateOrderCreated,
    GetOrderNotFoundError,
    Order,
    OrderInput,
    OrdersClient,
    WatchOrdersChangedEvent,
    WatchOrdersClosedEvent,
)

# --- [VALUES] ---------------------------------------------------------------------------

LARGE = 9007199254740993
PAID: OrderInput = {"state": "paid", "total": LARGE}

# --- [TYPES] ----------------------------------------------------------------------------


class Leased:
    url = os.environ["ORDERS_SECURE_URL"]
    authority = os.environ["AUTHORITY"]


class Untrusted(Leased):
    authority = None


class Reader(Protocol):
    async def get_order(self, *, id: int) -> Order: ...


# --- [OPERATIONS] -----------------------------------------------------------------------


async def state(orders: Reader) -> str:
    return (await orders.get_order(id=4))["state"]


# --- [TESTS] ----------------------------------------------------------------------------


def calls(orders: OrdersClient, authorization: str) -> None:
    order: Order = orders.get_order(id=LARGE, tag=("a b", "c&d"), x_trace=7, session="a;b")
    assert order == {"id": LARGE, "state": "open", "note": f"GET /orders/{LARGE}?tag=a%20b&tag=c%26d 7 session=a%3Bb{authorization}"}
    assert orders.get_order(id=3) == {"id": 3, "state": "refunded", "added": True}
    assert orders.get_order(id=9)["id"] == 9

    match orders.create_order(body=PAID):
        case CreateOrderCreated(body=created):
            assert_type(created.get("total"), int | None)
            assert created.get("total") == LARGE
        case CreateOrderAccepted():
            raise AssertionError
    match orders.create_order(body={"state": "paid", "total": 1}):
        case CreateOrderAccepted(status, body=queued):
            assert_type(queued["job"], str)
            assert (status, queued["job"]) == (202, "j1")
        case CreateOrderCreated():
            raise AssertionError

    files = [File(b"one", "one.png"), File(io.BytesIO(b"two"))]
    arrived: str = orders.add_photos(id="a/b", files=files, caption="Désert", size={"width": 3})
    assert arrived.split("\n") == ["a%2Fb", "caption:DÃ©sert", "files:one.png:image/png:one", "files:upload:image/png:two", 'size:application/json:{"width":3}']
    assert orders.write_note(id=7, body="Désert") == "text/plain; charset=utf-8 DÃ©sert"
    assert orders.change_note(id=7, body=None) == "application/json null"
    assert orders.label_order(body=7, body2={"text": "fragile"}) == 'application/json {"text":"fragile"}'
    for identifier in ("", ".."):
        with raises(ValueError):
            orders.add_photos(id=identifier, files=[])


def options(orders: OrdersClient, authorization: str) -> None:
    orders.cancel_order(id=7)  # ty: ignore[deprecated]
    assert orders.get_order(id=7).get("note") == f"GET /orders/7{authorization}", "the cookie of the answer before went along"
    with orders.with_options(headers={"authorization": "Bearer bob"}) as bob:
        assert bob.get_order(id=7).get("note") == "GET /orders/7 Bearer bob"
    assert orders.get_order(id=7).get("note") == f"GET /orders/7{authorization}"
    with raises(httpx2.ReadTimeout):
        orders.with_options(timeout=0.05).get_order(id=2)


def failures(orders: OrdersClient) -> None:
    with raises(GetOrderNotFoundError) as missing:
        orders.get_order(id=0)
    assert_type(missing.value.body["title"], str)
    assert (str(missing.value), missing.value.status, missing.value.body["title"]) == ("GET /orders/0 answered 404", 404, "none")
    assert pickle.loads(pickle.dumps(missing.value)).body == missing.value.body
    with raises(CancelOrderDefaultError) as refused:
        orders.cancel_order(id=0)  # ty: ignore[deprecated]
    assert (refused.value.status, refused.value.body["title"]) == (409, "shipped")
    with raises(UndocumentedAnswerError) as foreign:
        orders.get_order(id=1)
    assert (foreign.value.status, foreign.value.headers["Content-Type"], foreign.value.body) == (404, "text/plain", b"404 page not found")
    typed, stated = (orders.with_options(headers=headers) for headers in ({"X-Type": "text/plain"}, {"X-Status": "203"}))
    streams = (stream for others in (typed, stated) for stream in (others.watch_orders(), others.export_orders()))
    for call in (*(partial(orders.get_order, id=number) for number in (5, 6, 8)), *(partial(list[object], stream) for stream in streams)):
        with raises(UndocumentedAnswerError) as undocumented:
            call()
        assert undocumented.value.status in {200, 203}


def streams(orders: OrdersClient) -> None:
    seen = list[str]()
    for change in orders.watch_orders():
        match change:
            case WatchOrdersChangedEvent(data=order, id="7"):
                seen.append(order.get("note") or "")
            case WatchOrdersClosedEvent(data=text) | UnrecognizedEvent(data=text):
                seen.append(f"{change.name} {text}")
            case _:
                raise AssertionError(change)
    assert seen == ["é", "added unknown", "closed bye"]
    with closing(orders.with_options(headers={"X-Endless": "yes"}).watch_orders()) as changes:
        assert next(change for change in changes if change.data == "again").name == "closed"
    assert [order["id"] for order in orders.export_orders()] == [1, LARGE, 3]
    with raises(UndocumentedAnswerError) as broken:
        list(orders.with_options(headers={"X-Broken": "yes"}).export_orders())
    assert (broken.value.status, broken.value.body) == (200, b'{"id":3,"state":"open"')
    whole = list[Order]()
    with raises(httpx2.RemoteProtocolError):
        whole.extend(orders.export_orders(cut=True))
    assert [order["id"] for order in whole] == [1]


async def awaited(orders: AsyncOrdersClient) -> None:
    order: Order = await orders.get_order(id=LARGE)
    assert order["id"] == LARGE
    assert "files:upload:image/png:two" in await orders.add_photos(id="a", files=[File(io.BytesIO(b"two"))])
    with raises(GetOrderNotFoundError):
        await orders.get_order(id=0)
    assert [change.name async for change in orders.watch_orders()] == ["changed", "added", "closed"]
    assert [order["id"] async for order in orders.export_orders()] == [1, LARGE, 3]
    with raises(TimeoutError):
        async with asyncio.timeout(0.05):
            await orders.get_order(id=2)
    assert await state(orders) == "open"


async def a_stream_left_early_gives_its_connection_back() -> None:
    async with httpx2.AsyncClient(limits=httpx2.Limits(max_connections=1)) as http:
        orders = AsyncOrdersClient(http=http)
        async for change in orders.with_options(headers={"X-Endless": "yes"}).watch_orders():
            if change.data == "again":
                break
        async with asyncio.timeout(5):
            assert await state(orders) == "open"


async def many_streams_leave_room_for_a_call(orders: AsyncOrdersClient) -> None:
    endless = orders.with_options(headers={"X-Endless": "yes"})
    streams = [endless.watch_orders() for _ in range(101)]
    await asyncio.gather(*(anext(stream) for stream in streams))
    async with asyncio.timeout(5):
        assert await state(orders) == "open"
    for stream in streams:
        await stream.aclose()


async def a_stand_in_answers_in_place_of_a_client() -> None:
    orders = create_autospec(AsyncOrdersClient, instance=True)
    orders.get_order.return_value = {"id": 4, "state": "paid"}
    assert await state(orders) == "paid"


def both_clients_take_the_same_arguments_and_name_what_they_lack() -> None:
    assert inspect.signature(OrdersClient.add_photos) == inspect.signature(AsyncOrdersClient.add_photos)
    assert all("The client lacks `find_orders`" in (inspect.getdoc(client) or "") for client in (OrdersClient, AsyncOrdersClient))


async def main() -> None:
    async with AsyncOrdersClient() as orders, AsyncOrdersClient(Leased()) as leased:
        await awaited(orders)
        await awaited(leased)
        await many_streams_leave_room_for_a_call(orders)
    await a_stream_left_early_gives_its_connection_back()
    await a_stand_in_answers_in_place_of_a_client()


def misuse(orders: OrdersClient, later: AsyncOrdersClient) -> None:
    orders.create_order(body={"state": "lost"})  # ty: ignore[invalid-argument-type]
    orders.create_order(body={"id": 1, "state": "open"})  # ty: ignore[invalid-argument-type, unknown-typed-dict-constructor-key]
    orders.get_order()  # ty: ignore[missing-argument]
    orders.find_orders()  # ty: ignore[missing-attribute]
    orders.get_order(id=7)["detail"]  # ty: ignore[invalid-typed-dict-key]
    later.get_order(id=7)["id"]  # ty: ignore[not-subscriptable]


# --- [ENTRY_POINTS] ---------------------------------------------------------------------

for authorization, client in (("", OrdersClient()), (" Bearer amber", OrdersClient(Leased(), headers={"Authorization": "Bearer amber"}))):
    with client as orders:
        calls(orders, authorization)
        options(orders, authorization)
        failures(orders)
        streams(orders)
both_clients_take_the_same_arguments_and_name_what_they_lack()
asyncio.run(main())
with raises(httpx2.ConnectError, match="CERTIFICATE_VERIFY_FAILED"):
    OrdersClient(Untrusted()).get_order(id=7)
