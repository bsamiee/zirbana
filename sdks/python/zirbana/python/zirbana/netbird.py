"""Builders of a definition, and the types they accept.

`zirbana-bindings` writes this file from the schema of the definition. Change a type or a description
where the schema declares it, and the form of this file in the generator's `python.rs`.
"""

from zirbana._values import Declaration, build

__all__ = ["Network", "network"]



class Network(Declaration):
    """Declaration that `netbird.network()` makes."""

    __slots__ = ()


def network(endpoint: str, /, *, credential: str | None = None) -> Network:
    """Declaration that `netbird.network()` makes.

    Args:
        endpoint: Management API root over HTTPS, including its API path. Hosted and self-managed endpoints use the same contract.
    """
    return build(Network, {"endpoint": endpoint, "credential": credential}, tag="netbird.network")
