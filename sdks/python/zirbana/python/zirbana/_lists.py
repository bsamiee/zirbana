"""Sequence arguments for generated builders."""

from collections.abc import Collection
from typing import override, Protocol, SupportsIndex

# --- [TYPES] ----------------------------------------------------------------------------


class ListOf[Item](Collection[Item], Protocol):
    """An indexed collection with membership tests for arbitrary objects. Strings accept only text."""

    @override
    def __contains__(self, item: object, /) -> bool: ...
    def __getitem__(self, index: SupportsIndex, /) -> Item: ...


# --- [EXPORTS] --------------------------------------------------------------------------

__all__ = ()
