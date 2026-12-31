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

__all__ = ["Order", "Vps", "vps"]


class Order(TypedDict, closed=True):
    """Purchase and set up a prepaid VPS in the selected data center."""

    price: str
    """The catalog price item ID including the selected currency and prepaid term."""
    template: int
    paymentMethod: NotRequired[int]
    postInstallScript: NotRequired[int]


class Vps(_values.Declaration):
    """A VPS plan in the Hostinger billing catalog. Without `order`, the plan prices the offering and creates nothing."""

    __slots__ = ()


def vps(
    *,
    plan: str,
    credential: str | None = None,
    data_center: int | None = None,
    order: Order | None = None,
) -> Vps:
    """A VPS plan in the Hostinger billing catalog. Without `order`, the plan prices the offering and creates nothing.

    Args:
        plan: The billing catalog item ID of the VPS plan.
        credential: Credential variable prefix for Hostinger.
        data_center: The VPS data center ID. Omit it to discover every VPS data center the account can see. Required with `order`.
    """
    return _values.build(
        Vps,
        {"plan": plan, "credential": credential, "dataCenter": data_center, "order": order},
        tag="hostinger.vps",
    )
