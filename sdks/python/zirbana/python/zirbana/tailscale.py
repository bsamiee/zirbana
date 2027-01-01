"""Builders of a definition and the types they take, written by `cargo xtask generate` from the schema of the definition."""

from zirbana import _values
lazy import zirbana
lazy from zirbana._values import ListOf
lazy from collections.abc import Mapping
lazy from string.templatelib import Template
lazy from typing import Any, Literal, NotRequired, overload, TypedDict

__all__ = ["tailnet"]



def tailnet(tailnet: str, /, *, credential: str | None = None, tags: ListOf[str] | None = None) -> zirbana.Mesh:
    """Tailscale network, reached with the account that owns it.

    Args:
        tags: Tags with which machines join. The policy file of the tailnet has to name an owner for each. Without a tag, a machine belongs to the user of the credential, and its login expires.
    """
    return _values.build(
        zirbana.Mesh,
        {"tailnet": tailnet, "credential": credential, "tags": tags},
        tag="tailscale.tailnet",
    )
