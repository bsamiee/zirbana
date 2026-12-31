"""Builders of a definition, and the types they accept.

`zirbana-bindings` writes this file from the schema of the definition. Change a type or a description
where the schema declares it, and the form of this file in the generator's `python.rs`.
"""

from zirbana import _values
lazy import zirbana
lazy from zirbana._lists import ListOf
lazy from collections.abc import Mapping
lazy from string.templatelib import Template
lazy from typing import Any, Literal, NotRequired, overload, TypedDict

__all__ = ["Network", "network"]


class Network(_values.Declaration):
    """WireGuard network between the machines themselves, without an account. Each machine makes its private key and keeps it."""

    __slots__ = ()


def network(
    *,
    mtu: int | None = None,
    port: int | None = None,
    range: zirbana.Ipv4Net | None = None,
    relay: zirbana.Machine | None = None,
) -> Network:
    """WireGuard network between the machines themselves, without an account. Each machine makes its private key and keeps it.

    Args:
        mtu: Largest packet inside the network in bytes. The default passes every usual path. State `1420` where all machines reach each other with packets of 1500 bytes, and up to `8921` in a network with jumbo frames.
        port: UDP port at which machines reach each other. `apply` opens it in the networks it creates, and on machines with `upkeep.firewall` for the others alone.
        range: Private IPv4 range that numbers the machines, such as `10.77.0.0/24`. By default, the engine picks one that no machine and no declared network uses, and keeps it.
        relay: Machine that forwards between two others when neither has an address that the other reaches. It can read what it forwards.
    """
    return _values.build(Network, {"mtu": mtu, "port": port, "range": range, "relay": relay}, tag="wireguard.network")
