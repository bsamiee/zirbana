"""The lists a builder takes."""

from collections.abc import Iterator
from typing import Protocol, SupportsIndex

# --- [TYPES] ----------------------------------------------------------------------------


class ListOf[Item](Protocol):
    """A sequence of items. Text is refused, as it is a sequence of its characters."""

    def __contains__(self, item: object, /) -> bool: ...
    def __getitem__(self, index: SupportsIndex, /) -> Item: ...
    def __iter__(self) -> Iterator[Item]: ...
    def __len__(self) -> int: ...


# --- [EXPORTS] --------------------------------------------------------------------------

__all__ = ()
