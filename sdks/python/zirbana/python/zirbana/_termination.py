"""Drain the workers of a process on SIGTERM."""

import asyncio
from collections.abc import Generator
from contextlib import contextmanager, suppress
import signal
from typing import Final

# --- [VALUES] ---------------------------------------------------------------------------

_draining: Final[dict[asyncio.Event, asyncio.AbstractEventLoop]] = {}

# --- [OPERATIONS] -----------------------------------------------------------------------


def _drain(number: int, frame: object) -> None:
    """Drain every worker, and leave the next signal to end the process."""
    signal.signal(number, _end)
    if not _draining:
        _end(number, frame)
    for requested, loop in tuple(_draining.items()):
        loop.call_soon_threadsafe(requested.set)


def _end(number: int, _frame: object) -> None:
    signal.signal(number, signal.SIG_DFL)
    signal.raise_signal(number)


@contextmanager
def termination() -> Generator[asyncio.Event]:
    """Set an event on SIGTERM, at once if it has arrived before. A program that handles SIGTERM keeps its handler, and the first worker needs the main thread."""
    requested = asyncio.Event()
    _draining[requested] = asyncio.get_running_loop()
    try:
        held = signal.getsignal(signal.SIGTERM)
        if held is _end:
            requested.set()
        elif held is signal.SIG_DFL:
            with suppress(ValueError):
                signal.signal(signal.SIGTERM, _drain)
        yield requested
    finally:
        del _draining[requested]
        if not _draining and signal.getsignal(signal.SIGTERM) is _drain:
            with suppress(ValueError):
                signal.signal(signal.SIGTERM, signal.SIG_DFL)


# --- [EXPORTS] --------------------------------------------------------------------------

__all__ = ()
