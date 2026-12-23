# --- [DECLARATIONS] --------------------------------------------------------------------

from types import EllipsisType
from zirbana import definition
import zirbana.values

__all__ = ["dns", "flexible_server", "virtual_machine", "virtual_network", "vm"]

def virtual_machine(*, credential: str | None | EllipsisType = ..., region: str, size: str, subscription: str, zone: str | None | EllipsisType = ...) -> definition.CapacityAzureVirtualMachine:
    return zirbana.values.written({"azure.virtualMachine": {**({"credential": credential} if not (isinstance(credential, EllipsisType)) else {}), "region": region, "size": size, "subscription": subscription, **({"zone": zone} if not (isinstance(zone, EllipsisType)) else {})}})

def flexible_server(*, credential: str | None | EllipsisType = ..., region: str, size: str, subscription: str, tier: str) -> definition.FormAzureFlexibleServer:
    return zirbana.values.written({"azure.flexibleServer": {**({"credential": credential} if not (isinstance(credential, EllipsisType)) else {}), "region": region, "size": size, "subscription": subscription, "tier": tier}})

def virtual_network(subscription: str, resource_group: str, region: str, /, *, credential: str | None | EllipsisType = ..., existing: str | None | EllipsisType = ...) -> definition.NetworkProviderAzureVirtualNetwork:
    return zirbana.values.written({"azure.virtualNetwork": {"subscription": subscription, "resourceGroup": resource_group, "region": region, **({"credential": credential} if not (isinstance(credential, EllipsisType)) else {}), **({"existing": existing} if not (isinstance(existing, EllipsisType)) else {})}})

def vm(resource_group: str, image: definition.AzureVmImage, network_interface: str, user: definition.UserName, /, *, private: bool | None = None) -> definition.ServerAzureVm:
    return zirbana.values.written({"azure.vm": {"resourceGroup": resource_group, "image": image, "networkInterface": network_interface, "user": user, **({"private": private} if not (private is None) else {})}})

def dns(domain: str, /, *, credential: str | None | EllipsisType = ..., resource_group: str, subscription: str) -> definition.ZoneAzureDns:
    """A public Azure DNS zone in its subscription and resource group.

    Args:
        domain: The identity of the zone, including its domain.
    """
    return zirbana.values.written({"azure.dns": {"id": definition.ZoneId(zirbana.values.named("zone", domain, "azure.dns", "domain")), **({"credential": credential} if not (isinstance(credential, EllipsisType)) else {}), "resourceGroup": resource_group, "subscription": subscription}})
