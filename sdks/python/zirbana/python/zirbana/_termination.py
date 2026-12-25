"""Drain the workers of a process on SIGTERM."""

import asyncio
from collections.abc import Generator
from contextlib import contextmanager, suppress
import signal
from typing import Final

# --- [VALUES] ---------------------------------------------------------------------------

_draining: Final[dict[asyncio.Event, asyncio.AbstractEventLoop]] = {}

# --- [OPERATIONS] -----------------------------------------------------------------------


def _drain(number: int, _frame: object) -> None:
    """Drain every worker. The next signal ends the process, as this one does without a worker."""
    signal.signal(number, signal.SIG_DFL)
    if not _draining:
        signal.raise_signal(number)
    for requested, loop in tuple(_draining.items()):
        loop.call_soon_threadsafe(requested.set)


@contextmanager
def termination() -> Generator[asyncio.Event]:
    """Set an event on SIGTERM, unless the program handles it or has no worker in its main thread."""
    requested = asyncio.Event()
    _draining[requested] = asyncio.get_running_loop()
    if signal.getsignal(signal.SIGTERM) is signal.SIG_DFL:
        with suppress(ValueError):
            signal.signal(signal.SIGTERM, _drain)
    try:
        yield requested
    finally:
        del _draining[requested]


# --- [EXPORTS] --------------------------------------------------------------------------

__all__ = ()
