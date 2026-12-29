"""Builders of a definition, and the types they accept.

`zirbana-bindings` writes this file from the schema of the definition. Change a type or a description
where the schema declares it, and the form of this file in the generator's `python.rs`.
"""

from zirbana._values import Declaration, build

__all__ = ["Tailnet", "tailnet"]



class Tailnet(Declaration):
    """Tailscale network that already connects the machines."""

    __slots__ = ()



def tailnet(tailnet: str, /, *, credential: str | None = None) -> Tailnet:
    """Tailscale network that already connects the machines."""
    return build(Tailnet, {"tailnet": tailnet, "credential": credential}, tag="tailscale.tailnet")
