import asyncio
from contextlib import aclosing, closing
from functools import partial
import inspect
import io
import os
import pickle
from typing import assert_type, override, Protocol
from unittest.mock import create_autospec
import httpx2
from app_resources import get_orders
from app_resources.clients import AnswerError, File, UndocumentedAnswerError, UnrecognizedEvent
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
    def get_order(self, *, id: int) -> Order: ...


class AsyncReader(Protocol):
    async def get_order(self, *, id: int) -> Order: ...


class Closed(OrdersClient):
    @override
    def get_order(self, *, id: int, tag: object = None, x_trace: object = None, session: object = None) -> Order:
        return {"id": id, "state": "closed"}


# --- [OPERATIONS] -----------------------------------------------------------------------


def state(orders: Reader) -> str:
    return orders.get_order(id=4)["state"]


async def state_later(orders: AsyncReader) -> str:
    return (await orders.get_order(id=4))["state"]


def described(failure: AnswerError) -> tuple[str, int, object]:
    return failure.request, failure.status, failure.body


# --- [TESTS] ----------------------------------------------------------------------------


def calls(orders: OrdersClient, authorization: str) -> None:
    order: Order = orders.get_order(id=LARGE, tag=("a b", "c&d"), x_trace=7, session="a;b")
    assert order == {"id": LARGE, "state": "open", "note": f"GET /orders/{LARGE}?tag=a%20b&tag=c%26d 7 session=a%3Bb{authorization}"}
    assert orders.get_order(id=3) == {"id": 3, "state": "refunded", "added": True}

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
    arrived: str = orders.add_photos(id="a/b", body={"files": files, "caption": "Désert", "size": {"width": 3}})
    assert arrived.split("\n") == ["a%2Fb", "files:one.png:image/png:one", "files:upload:image/png:two", "caption:DÃ©sert", 'size:application/json:{"width":3}']
    assert orders.write_note(id=7, body="Désert") == "text/plain; charset=utf-8 DÃ©sert"
    assert orders.change_note(id=7, body=None) == "application/json null"
    for identifier in ("", ".."):
        try:
            orders.add_photos(id=identifier, body={"files": []})
        except ValueError as error:
            assert "another path" in str(error)
        else:
            raise AssertionError(identifier)


def options(orders: OrdersClient, authorization: str) -> None:
    orders.cancel_order(id=7)  # ty: ignore[deprecated]
    assert orders.get_order(id=7).get("note") == f"GET /orders/7{authorization}", "the cookie of the answer before went along"
    bob = orders.with_options(headers={"authorization": "Bearer bob"})
    with bob:
        assert bob.get_order(id=7).get("note") == "GET /orders/7 Bearer bob"
    assert orders.get_order(id=7).get("note") == f"GET /orders/7{authorization}"
    try:
        orders.with_options(timeout=0.05).get_order(id=2)
    except httpx2.ReadTimeout as error:
        assert error.request.url.path == "/orders/2"
    else:
        raise AssertionError


def failures(orders: OrdersClient) -> None:
    try:
        orders.get_order(id=0)
    except (GetOrderNotFoundError, UndocumentedAnswerError) as failure:
        match failure:
            case GetOrderNotFoundError(body=problem):
                assert_type(problem["title"], str)
                assert described(failure) == ("GET /orders/0", 404, {"title": "none"})
                assert str(failure) == "GET /orders/0 answered 404"
                assert pickle.loads(pickle.dumps(failure)).body == problem
            case UndocumentedAnswerError():
                raise
    else:
        raise AssertionError
    try:
        orders.cancel_order(id=0)  # ty: ignore[deprecated]
    except CancelOrderDefaultError as failure:
        assert described(failure) == ("DELETE /orders/0", 409, {"title": "shipped"})
    else:
        raise AssertionError
    try:
        orders.get_order(id=1)
    except AnswerError as failure:
        assert_type(failure.body, object)
        assert isinstance(failure, UndocumentedAnswerError)
        assert (failure.status, failure.headers["Content-Type"], failure.body) == (404, "text/plain", b"404 page not found")
    else:
        raise AssertionError
    typed, stated = (orders.with_options(headers=headers) for headers in ({"X-Type": "text/plain"}, {"X-Status": "203"}))
    streams = (stream for others in (typed, stated) for stream in (others.watch_orders(), others.export_orders()))
    for call in (*(partial(orders.get_order, id=number) for number in (5, 6, 8)), *(partial(list[object], stream) for stream in streams)):
        try:
            answer = call()
        except UndocumentedAnswerError as failure:
            assert failure.status in {200, 203}
        else:
            raise AssertionError(answer)
    assert orders.get_order(id=9)["id"] == 9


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
    try:
        orders_read = [*orders.with_options(headers={"X-Broken": "yes"}).export_orders()]
    except UndocumentedAnswerError as failure:
        assert (failure.status, failure.body) == (200, b'{"id":3,"state":"open"')
    else:
        raise AssertionError(orders_read)
    whole = list[Order]()
    try:
        whole.extend(orders.export_orders(cut=True))
    except httpx2.RemoteProtocolError:
        assert [order["id"] for order in whole] == [1]
    else:
        raise AssertionError


async def awaited(orders: AsyncOrdersClient) -> None:
    order: Order = await orders.get_order(id=LARGE)
    assert order["id"] == LARGE
    assert "files:upload:image/png:two" in await orders.add_photos(id="a", body={"files": [File(io.BytesIO(b"two"))]})
    try:
        await orders.get_order(id=0)
    except GetOrderNotFoundError as failure:
        assert failure.body["title"] == "none"
    else:
        raise AssertionError
    assert [change.name async for change in orders.watch_orders()] == ["changed", "added", "closed"]
    async with aclosing(orders.with_options(headers={"X-Endless": "yes"}).watch_orders()) as changes:
        async for change in changes:
            if change.data == "again":
                break
    assert [order["id"] async for order in orders.export_orders()] == [1, LARGE, 3]
    try:
        async with asyncio.timeout(0.05):
            await orders.get_order(id=2)
    except TimeoutError:
        assert await state_later(orders) == "open"
    else:
        raise AssertionError


async def a_stream_left_early_gives_its_connection_back() -> None:
    async with httpx2.AsyncClient(limits=httpx2.Limits(max_connections=1)) as http:
        orders = AsyncOrdersClient(http=http)
        async for change in orders.with_options(headers={"X-Endless": "yes"}).watch_orders():
            if change.data == "again":
                break
        async with asyncio.timeout(5):
            assert await state_later(orders) == "open"


async def many_streams_leave_room_for_a_call(orders: AsyncOrdersClient) -> None:
    endless = orders.with_options(headers={"X-Endless": "yes"})
    streams = [endless.watch_orders() for _ in range(101)]
    await asyncio.gather(*(anext(stream) for stream in streams))
    async with asyncio.timeout(5):
        assert await state_later(orders) == "open"
    for stream in streams:
        await stream.aclose()


async def stand_ins() -> None:
    orders, later = create_autospec(OrdersClient, instance=True), create_autospec(AsyncOrdersClient, instance=True)
    orders.get_order.return_value = later.get_order.return_value = {"id": 4, "state": "paid"}
    assert (state(orders), await state_later(later), state(Closed())) == ("paid", "paid", "closed")
    assert inspect.signature(OrdersClient.get_order) == inspect.signature(AsyncOrdersClient.get_order)
    assert "The client lacks `find_orders`" in (inspect.getdoc(OrdersClient) or "")


async def main() -> None:
    async with AsyncOrdersClient() as orders, AsyncOrdersClient(Leased()) as leased:
        await awaited(orders)
        await awaited(leased)
        await many_streams_leave_room_for_a_call(orders)
    await a_stream_left_early_gives_its_connection_back()
    await stand_ins()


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
        assert state(orders) == "open"
        calls(orders, authorization)
        options(orders, authorization)
        failures(orders)
        streams(orders)
asyncio.run(main())
try:
    OrdersClient(Untrusted()).get_order(id=7)
except httpx2.ConnectError as error:
    assert "CERTIFICATE_VERIFY_FAILED" in str(error)
else:
    raise AssertionError
assert get_orders().authority is None
