"""Tell the workers and live readers of a process that SIGTERM asks it to stop."""

import asyncio
from collections.abc import Callable, Generator
from contextlib import contextmanager, suppress
import signal
import threading
from types import FrameType
from typing import Any, Final, override

# --- [VALUES] ---------------------------------------------------------------------------

_LISTENERS: Final[dict[asyncio.Event | threading.Event, Callable[[], object]]] = {}

# --- [TYPES] ----------------------------------------------------------------------------


class _Termination(asyncio.Event):
    pending = False

    @override
    def is_set(self) -> bool:
        return self.pending or super().is_set()


class _Handler:
    """Handler of SIGTERM that wakes the listeners and calls the one that stood there, as a web server has its own.

    It stays after a signal it passed on, so that whoever listens later stops at once, until that server puts back what it found.
    """

    def __init__(self, former: Any, /) -> None:
        self.former = former
        self.has_run = False

    def __call__(self, number: int, frame: FrameType | None, /) -> None:
        """Wake every listener. Where no handler stood, the next signal ends the process, as this one does without a listener."""
        self.has_run = True
        listeners = tuple(_LISTENERS.values())
        if not callable(self.former):
            signal.signal(number, signal.SIG_DFL)
            if not listeners:
                signal.raise_signal(number)
        for wake in listeners:
            wake()
        if callable(self.former):
            self.former(number, frame)


# --- [OPERATIONS] -----------------------------------------------------------------------


@contextmanager
def termination() -> Generator[asyncio.Event]:
    """Set an event of this event loop on SIGTERM."""
    requested, loop = _Termination(), asyncio.get_running_loop()

    def wake() -> None:
        requested.pending = True
        with suppress(RuntimeError):
            loop.call_soon_threadsafe(requested.set)

    with _listen(requested, wake):
        yield requested


@contextmanager
def blocking_termination() -> Generator[threading.Event]:
    """Set an event for a thread that looks at it on SIGTERM."""
    requested = threading.Event()
    with _listen(requested, requested.set):
        yield requested


@contextmanager
def _listen(requested: asyncio.Event | threading.Event, wake: Callable[[], object], /) -> Generator[None]:
    """Hear of SIGTERM, unless the process ignores it. Only the main thread can set a handler, and all others hear what it does."""
    current = signal.getsignal(signal.SIGTERM)
    if any(other.is_set() for other in tuple(_LISTENERS)) or (isinstance(current, _Handler) and current.has_run):
        requested.set()
    elif not isinstance(current, _Handler) and (current is signal.SIG_DFL or callable(current)):
        with suppress(ValueError):
            signal.signal(signal.SIGTERM, _Handler(current))
    _LISTENERS[requested] = wake
    try:
        yield
    finally:
        del _LISTENERS[requested]
        current = signal.getsignal(signal.SIGTERM)
        if not _LISTENERS and isinstance(current, _Handler) and not current.has_run:
            with suppress(ValueError):
                signal.signal(signal.SIGTERM, current.former)


# --- [EXPORTS] --------------------------------------------------------------------------

__all__ = ()
