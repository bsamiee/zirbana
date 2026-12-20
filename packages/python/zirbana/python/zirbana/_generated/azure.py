# --- [DECLARATIONS] --------------------------------------------------------------------

from types import EllipsisType
from zirbana import _generated, _kernel

__all__ = ["dns", "flexible_server", "virtual_machine", "virtual_network", "vm"]

def virtual_machine(*, credential: str | None | EllipsisType = ..., region: str, size: str, subscription: str, zone: str | None | EllipsisType = ...) -> _generated.CapacityAzureVirtualMachine:
    return _kernel.written({"azure.virtualMachine": {**({"credential": None if credential is None else credential} if not (isinstance(credential, EllipsisType)) else {}), "region": region, "size": size, "subscription": subscription, **({"zone": None if zone is None else zone} if not (isinstance(zone, EllipsisType)) else {})}})

def flexible_server(*, credential: str | None | EllipsisType = ..., region: str, size: str, subscription: str, tier: str) -> _generated.FormAzureFlexibleServer:
    return _kernel.written({"azure.flexibleServer": {**({"credential": None if credential is None else credential} if not (isinstance(credential, EllipsisType)) else {}), "region": region, "size": size, "subscription": subscription, "tier": tier}})

def virtual_network(subscription: str, resource_group: str, region: str, /, *, credential: str | None | EllipsisType = ..., existing: str | None | EllipsisType = ...) -> _generated.NetworkProviderAzureVirtualNetwork:
    return _kernel.written({"azure.virtualNetwork": {"subscription": subscription, "resourceGroup": resource_group, "region": region, **({"credential": None if credential is None else credential} if not (isinstance(credential, EllipsisType)) else {}), **({"existing": None if existing is None else existing} if not (isinstance(existing, EllipsisType)) else {})}})

def vm(resource_group: str, image: _generated.AzureVmImage, network_interface: str, user: _generated.UserName, /, *, private: bool | None = None) -> _generated.ServerAzureVm:
    return _kernel.written({"azure.vm": {"resourceGroup": resource_group, "image": image, "networkInterface": network_interface, "user": user, **({"private": private} if not (private is None) else {})}})

def dns(domain: str, /, *, credential: str | None | EllipsisType = ..., resource_group: str, subscription: str) -> _generated.ZoneAzureDns:
    """A public Azure DNS zone in its subscription and resource group.

    Args:
        domain: The identity of the zone, including its domain.
    """
    return _kernel.written({"azure.dns": {"id": _generated.ZoneId(_kernel.named("zone", domain, "azure.dns", "domain")), **({"credential": None if credential is None else credential} if not (isinstance(credential, EllipsisType)) else {}), "resourceGroup": resource_group, "subscription": subscription}})
