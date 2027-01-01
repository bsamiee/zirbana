import asyncio
import os

from app_resources.clients.stock import StockClient, StockClientSync
from app_resources.clients.stock.stock.v1.item_pb import Item
from connectrpc.code import Code
from connectrpc.errors import ConnectError
import pyqwest
from pytest import raises


class Leased:
    url = os.environ["STOCK_SECURE_URL"]
    authority = os.environ["AUTHORITY"]


async def awaited(stock: StockClient) -> None:
    async with stock:
        count: int = (await stock.get(Item(id="pen"))).count
        assert count == 9007199254740993
        async for item in stock.watch(Item(id="pen")):
            if item.count == 2:
                break
        with raises(ConnectError) as missing:
            await stock.get(Item(id="none"))
        assert (missing.value.code, missing.value.message) == (Code.NOT_FOUND, "none")


def blocking(stock: StockClientSync) -> None:
    with stock:
        assert stock.get(Item(id="pen")).id == "pen"
        assert next(item for item in stock.watch(Item(id="pen")) if item.count == 2).id == "pen"


def shared(transport: pyqwest.SyncHTTPTransport) -> None:
    http = pyqwest.SyncClient(transport)
    for _ in range(2):
        with StockClientSync(http_client=http, timeout_ms=5000) as stock:
            assert stock.get(Item(id="pen")).id == "pen"


def misuse(stock: StockClientSync) -> None:
    stock.get(Item(name="pen"))  # ty: ignore[unknown-argument]
    stock.remove(Item(id="pen"))  # ty: ignore[missing-attribute]


for connection in (None, Leased()):
    asyncio.run(awaited(StockClient(connection)))
    blocking(StockClientSync(connection))
shared(pyqwest.SyncHTTPTransport(http_version=pyqwest.HTTPVersion.HTTP2))
with raises(ConnectError) as untrusted:
    StockClientSync(type("Untrusted", (Leased,), {"authority": None})()).get(Item(id="pen"))
assert untrusted.value.code is Code.UNAVAILABLE
