"""Drain the workers of a process on SIGTERM."""

import asyncio
from collections.abc import Generator
from contextlib import contextmanager, suppress
import signal
from typing import Final, override

# --- [VALUES] ---------------------------------------------------------------------------

_WORKERS: Final[dict[_Termination, asyncio.AbstractEventLoop]] = {}

# --- [TYPES] ----------------------------------------------------------------------------


class _Termination(asyncio.Event):
    pending = False

    @override
    def is_set(self) -> bool:
        return self.pending or super().is_set()


# --- [OPERATIONS] -----------------------------------------------------------------------


def _drain(number: int, _frame: object) -> None:
    """Drain every worker. The next signal ends the process, as this one does without a worker."""
    signal.signal(number, signal.SIG_DFL)
    if not _WORKERS:
        signal.raise_signal(number)
    for requested, loop in tuple(_WORKERS.items()):
        requested.pending = True
        loop.call_soon_threadsafe(requested.set)


@contextmanager
def termination() -> Generator[asyncio.Event]:
    """Set an event on SIGTERM, unless the program handles it or has no worker in its main thread."""
    requested = _Termination()
    _WORKERS[requested] = asyncio.get_running_loop()
    try:
        action = signal.getsignal(signal.SIGTERM)
        if any(worker.pending for worker in tuple(_WORKERS)):
            requested.set()
        elif action is signal.SIG_DFL:
            with suppress(ValueError):
                signal.signal(signal.SIGTERM, _drain)
        yield requested
    finally:
        del _WORKERS[requested]
        if not _WORKERS and signal.getsignal(signal.SIGTERM) is _drain:
            with suppress(ValueError):
                signal.signal(signal.SIGTERM, signal.SIG_DFL)


# --- [EXPORTS] --------------------------------------------------------------------------

__all__ = ()
