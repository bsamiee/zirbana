# --- [DECLARATIONS] ---------------------------------------------------------------------

from typing import NotRequired, TypedDict, cast
import zirbana
import zirbana._values

__all__ = ["HostingerOrder", "HostingerVps", "vps"]

class HostingerOrder(TypedDict):
    """Purchase and set up a prepaid VPS in the selected data center."""

    paymentMethod: NotRequired[int]
    postInstallScript: NotRequired[int]
    price: str
    """The catalog price item ID including the selected currency and prepaid term."""
    template: int

class HostingerVps(TypedDict):
    """A VPS plan in the Hostinger billing catalog. Without `order`, the plan prices the offering and creates nothing."""

    credential: NotRequired[str]
    """Credential variable prefix for Hostinger."""
    dataCenter: NotRequired[int]
    """The VPS data center ID. Omit it to discover every VPS data center the account can see. Required with `order`."""
    order: NotRequired[HostingerOrder]
    plan: str
    """The billing catalog item ID of the VPS plan."""

def vps(*, credential: str | None = None, data_center: int | None = None, order: HostingerOrder | None = None, plan: str) -> zirbana.CapacityHostingerVps:
    """A VPS plan in the Hostinger billing catalog. Without `order`, the plan prices the offering and creates nothing.

    Args:
        credential: Credential variable prefix for Hostinger.
        data_center: The VPS data center ID. Omit it to discover every VPS data center the account can see. Required with `order`.
        plan: The billing catalog item ID of the VPS plan.
    """
    return cast(zirbana.CapacityHostingerVps, zirbana._values.build({"builder":"hostinger.vps","kind":"Capacity","tag":"hostinger.vps"}, {"credential": credential, "dataCenter": data_center, "order": order, "plan": plan}))
