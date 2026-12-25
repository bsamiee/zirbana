"""The lists a builder takes."""

from collections.abc import Collection
from typing import override, Protocol, SupportsIndex

# --- [TYPES] ----------------------------------------------------------------------------


class ListOf[Item](Collection[Item], Protocol):
    """A sequence of items. Text is refused, as it is a sequence of its characters."""

    @override
    def __contains__(self, item: object, /) -> bool: ...
    def __getitem__(self, index: SupportsIndex, /) -> Item: ...


# --- [EXPORTS] --------------------------------------------------------------------------

__all__ = ()
