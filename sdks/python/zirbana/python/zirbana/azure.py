# --- [DECLARATIONS] ---------------------------------------------------------------------

from types import EllipsisType
import zirbana
import zirbana._values

__all__ = ["dns", "flexible_server", "virtual_machine", "virtual_network", "vm"]

def virtual_machine(*, credential: str | None | EllipsisType = ..., region: str, size: str, subscription: str, zone: str | None | EllipsisType = ...) -> zirbana.CapacityAzureVirtualMachine:
    """An Azure virtual machine size in a subscription and location.

    Args:
        credential: Credential variable prefix for Azure.
        region: The Azure location name to query.
        size: The virtual machine SKU name.
        subscription: Azure subscription used to discover available VM sizes.
        zone: A logical Availability Zone within the location. Omit it to discover the regional and zonal offerings.
    """
    return zirbana._values.written({"azure.virtualMachine": {**({"credential": credential} if not (isinstance(credential, EllipsisType)) else {}), "region": region, "size": size, "subscription": subscription, **({"zone": zone} if not (isinstance(zone, EllipsisType)) else {})}})

def flexible_server(*, credential: str | None | EllipsisType = ..., region: str, size: str, subscription: str, tier: str) -> zirbana.HostedServiceAzureFlexibleServer:
    """Azure Database for PostgreSQL Flexible Server. Provisioning is unavailable.

    Args:
        region: The Azure location name.
        size: The Flexible Server SKU name.
        subscription: The Azure subscription ID.
        tier: The Flexible Server SKU tier.
    """
    return zirbana._values.written({"azure.flexibleServer": {**({"credential": credential} if not (isinstance(credential, EllipsisType)) else {}), "region": region, "size": size, "subscription": subscription, "tier": tier}})

def virtual_network(subscription: str, resource_group: str, region: str, /, *, credential: str | None | EllipsisType = ..., existing: str | None | EllipsisType = ...) -> zirbana.NetworkProviderAzureVirtualNetwork:
    return zirbana._values.written({"azure.virtualNetwork": {"subscription": subscription, "resourceGroup": resource_group, "region": region, **({"credential": credential} if not (isinstance(credential, EllipsisType)) else {}), **({"existing": existing} if not (isinstance(existing, EllipsisType)) else {})}})

def vm(resource_group: str, image: zirbana.AzureVmImage, user: zirbana.UserName, /, *, network_interface: str | None | EllipsisType = ..., private: bool | None = None) -> zirbana.ServerAzureVm:
    """Provision a virtual machine with a caller-selected image.

    Args:
        user: Administrator username required by Azure for the VM.
        network_interface: The ARM resource ID of an existing network interface. Omit it to create one in the machine's network.
    """
    return zirbana._values.written({"azure.vm": {"resourceGroup": resource_group, "image": image, "user": user, **({"networkInterface": network_interface} if not (isinstance(network_interface, EllipsisType)) else {}), **({"private": private} if not (private is None) else {})}})

def dns(domain: str, /, *, credential: str | None | EllipsisType = ..., resource_group: str, subscription: str) -> zirbana.ZoneAzureDns:
    """A public Azure DNS zone in its subscription and resource group.

    Args:
        domain: Zone domain, serialized as `zone:<domain>`.
    """
    return zirbana._values.written({"azure.dns": {"id": zirbana.ZoneId(zirbana._values.named("zone", domain, "azure.dns", "domain")), **({"credential": credential} if not (isinstance(credential, EllipsisType)) else {}), "resourceGroup": resource_group, "subscription": subscription}})
