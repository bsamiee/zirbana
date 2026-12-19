# --- [DECLARATIONS] --------------------------------------------------------------------

from zirbana import _generated, _kernel

__all__ = ["dns", "flexible_server", "virtual_machine"]

def virtual_machine(*, region: str, size: str, subscription: str, zone: str | None = None) -> _generated.CapacityAzureVirtualMachine:
    return _kernel.written({"azure.virtualMachine": {"region": region, "size": size, "subscription": subscription, **({"zone": zone} if zone is not None else {})}})

def flexible_server(*, region: str, size: str, subscription: str, tier: str) -> _generated.FormAzureFlexibleServer:
    return _kernel.written({"azure.flexibleServer": {"region": region, "size": size, "subscription": subscription, "tier": tier}})

def dns(domain: str, /, *, resource_group: str, subscription: str) -> _generated.ZoneAzureDns:
    """A public Azure DNS zone in its subscription and resource group.

    Args:
        domain: The identity of the zone, including its domain.
    """
    return _kernel.written({"azure.dns": {"id": _generated.ZoneId(_kernel.named("zone", domain, "azure.dns", "domain")), "resourceGroup": resource_group, "subscription": subscription}})
