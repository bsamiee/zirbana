from collections.abc import Callable, Iterable
from pathlib import Path
from typing import ClassVar, override, TypedDict, Unpack
from connectrpc.client import ConnectClient, ConnectClientSync
from connectrpc.codec import Codec
from connectrpc.compression import Compression
from connectrpc.interceptor import Interceptor, InterceptorSync
from connectrpc.protocol import ProtocolType
import pyqwest
from zirbana.clients import Connection

# --- [TYPES] ----------------------------------------------------------------------------


class Options(TypedDict, total=False):
    """Options of Connect that both kinds of client take."""

    codec: Codec | None
    accept_compression: Iterable[Compression] | None
    send_compression: Compression | None
    """Compression of the requests, which are sent as they are by default, as a server refuses one that it does not know."""
    timeout_ms: int | None
    read_max_bytes: int | None


class _Transport(TypedDict):
    http_version: pyqwest.HTTPVersion
    tls_ca_cert: bytes | None
    tls_include_system_certs: bool
    connect_timeout: None
    follow_redirects: bool


type _Default = staticmethod[[], Connection]


class _Caller:
    _default: ClassVar[_Default]

    def __init_subclass__(cls, /, default: Callable[[], Connection] | None = None) -> None:
        super().__init_subclass__()
        if default is not None:
            cls._default = staticmethod(default)


class Client(_Caller, ConnectClient):
    """Client of Connect whose calls are awaited, over gRPC to the process of a connection."""

    def __init__(self, connection: Connection | None = None, /, *, interceptors: Iterable[Interceptor] = (), http_client: pyqwest.Client | None = None, **options: Unpack[Options]) -> None:
        """Call the process at `connection`, by default the one that the environment names.

        `http_client` is a client of the app with settings of its own, which stays open when this one closes.
        """
        connection = self._default() if connection is None else connection
        self._transport = pyqwest.HTTPTransport(**_transport(connection)) if http_client is None else None
        http_client = pyqwest.Client(self._transport) if http_client is None else http_client
        super().__init__(connection.url.rstrip("/"), protocol=ProtocolType.GRPC, interceptors=interceptors, http_client=http_client, **_uncompressed(options))

    @override
    async def close(self) -> None:
        await super().close()
        if self._transport is not None:
            await self._transport.aclose()


class ClientSync(_Caller, ConnectClientSync):
    """Client of Connect whose calls block until the answer is there, over gRPC to the process of a connection."""

    def __init__(self, connection: Connection | None = None, /, *, interceptors: Iterable[InterceptorSync] = (), http_client: pyqwest.SyncClient | None = None, **options: Unpack[Options]) -> None:
        """Call the process at `connection`, by default the one that the environment names.

        `http_client` is a client of the app with settings of its own, which stays open when this one closes.
        """
        connection = self._default() if connection is None else connection
        self._transport = pyqwest.SyncHTTPTransport(**_transport(connection)) if http_client is None else None
        http_client = pyqwest.SyncClient(self._transport) if http_client is None else http_client
        super().__init__(connection.url.rstrip("/"), protocol=ProtocolType.GRPC, interceptors=interceptors, http_client=http_client, **_uncompressed(options))

    @override
    def close(self) -> None:
        super().close()
        if self._transport is not None:
            self._transport.close()


# --- [OPERATIONS] -----------------------------------------------------------------------


def _uncompressed(options: Options, /) -> Options:
    return {"send_compression": None, **options}


def _transport(connection: Connection, /) -> _Transport:
    """Trust the authority of the connection alone, speak HTTP/2 without TLS too, follow no redirect and set no limit."""
    return {
        "http_version": pyqwest.HTTPVersion.HTTP2,
        "tls_ca_cert": None if connection.authority is None else Path(connection.authority).read_bytes(),
        "tls_include_system_certs": connection.authority is None,
        "connect_timeout": None,
        "follow_redirects": False,
    }
