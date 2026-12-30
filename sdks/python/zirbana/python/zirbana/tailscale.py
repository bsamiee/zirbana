"""Builders of a definition, and the types they accept.

`zirbana-bindings` writes this file from the schema of the definition. Change a type or a description
where the schema declares it, and the form of this file in the generator's `python.rs`.
"""

from zirbana._values import Declaration, build
lazy from zirbana._lists import ListOf

__all__ = ["Tailnet", "tailnet"]


class Tailnet(Declaration):
    """Tailscale network, reached with the account that owns it."""

    __slots__ = ()


def tailnet(tailnet: str, /, *, credential: str | None = None, tags: ListOf[str] | None = None) -> Tailnet:
    """Tailscale network, reached with the account that owns it.

    Args:
        tags: Tags with which machines join. The policy file of the tailnet has to name an owner for each. Without a tag, a machine belongs to the user of the credential, and its login expires.
    """
    return build(Tailnet, {"tailnet": tailnet, "credential": credential, "tags": tags}, tag="tailscale.tailnet")
