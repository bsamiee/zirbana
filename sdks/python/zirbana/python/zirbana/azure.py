# --- [DECLARATIONS] ---------------------------------------------------------------------

from collections.abc import MutableSequence
from typing import NotRequired, TypedDict, cast
import zirbana
import zirbana._values

__all__ = ["AzureBlob", "AzureDnsZone", "AzureFlexibleServer", "AzureVirtualMachine", "AzureVmImage", "AzureVmImageId", "AzureVmImageMarketplace", "AzureVmImageMarketplaceMarketplace", "blob", "dns", "flexible_server", "virtual_machine", "virtual_network"]

class AzureBlob(TypedDict):
    """Existing Azure Blob Storage container for remote state."""

    account: str
    """Storage account name."""
    container: str
    credential: NotRequired[str]
    """Credential variable prefix for Azure."""

class AzureDnsZone(TypedDict):
    adopt: NotRequired[str]
    """Native ID of an existing object to take over. The engine then manages it as one it created."""
    aliases: NotRequired[MutableSequence[zirbana.Address] | tuple[zirbana.Address, ...]]
    """Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data."""
    credential: NotRequired[str]
    existing: NotRequired[str]
    """Native ID of an object to read. The engine uses it and never changes or removes it."""
    id: str
    """Zone domain, serialized as `zone:<domain>`."""
    protect: NotRequired[bool]
    """Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it."""
    resourceGroup: str
    subscription: str

class AzureFlexibleServer(TypedDict):
    """Azure Database for PostgreSQL Flexible Server. Provisioning is unavailable."""

    credential: NotRequired[str]
    region: str
    """The Azure location name."""
    size: str
    """The Flexible Server SKU name."""
    subscription: str
    """The Azure subscription ID."""
    tier: str
    """The Flexible Server SKU tier."""

class AzureVirtualMachine(TypedDict):
    """An Azure virtual machine in a subscription and location. Without `image`, the plan prices the offering and creates nothing."""

    credential: NotRequired[str]
    """Credential variable prefix for Azure."""
    image: NotRequired[AzureVmImage]
    networkInterface: NotRequired[str]
    """The ARM resource ID of an existing network interface. Omit it to create one in the machine's network."""
    region: str
    """The Azure location name."""
    resourceGroup: NotRequired[str]
    """Resource group for the machine and the objects created with it. Required with `image`."""
    size: str
    """The virtual machine SKU name."""
    subscription: str
    """The Azure subscription ID."""
    zone: NotRequired[str]
    """A logical Availability Zone within the location. Omit it to discover the regional and zonal offerings."""

type AzureVmImage = AzureVmImageId | AzureVmImageMarketplace
"""An Azure image resource ID or a version of a platform image."""

class AzureVmImageId(TypedDict):
    id: str

class AzureVmImageMarketplace(TypedDict):
    marketplace: AzureVmImageMarketplaceMarketplace

class AzureVmImageMarketplaceMarketplace(TypedDict):
    offer: str
    publisher: str
    sku: str
    version: str

def virtual_machine(*, credential: str | None = None, image: AzureVmImage | None = None, network_interface: str | None = None, region: str, resource_group: str | None = None, size: str, subscription: str, zone: str | None = None) -> zirbana.CapacityAzureVirtualMachine:
    """An Azure virtual machine in a subscription and location. Without `image`, the plan prices the offering and creates nothing.

    Args:
        credential: Credential variable prefix for Azure.
        network_interface: The ARM resource ID of an existing network interface. Omit it to create one in the machine's network.
        region: The Azure location name.
        resource_group: Resource group for the machine and the objects created with it. Required with `image`.
        size: The virtual machine SKU name.
        subscription: The Azure subscription ID.
        zone: A logical Availability Zone within the location. Omit it to discover the regional and zonal offerings.
    """
    return cast(zirbana.CapacityAzureVirtualMachine, zirbana._values.build({"builder":"azure.virtualMachine","kind":"Capacity","tag":"azure.virtualMachine"}, {"credential": credential, "image": image, "networkInterface": network_interface, "region": region, "resourceGroup": resource_group, "size": size, "subscription": subscription, "zone": zone}))

def flexible_server(*, credential: str | None = None, region: str, size: str, subscription: str, tier: str) -> zirbana.HostedServiceAzureFlexibleServer:
    """Azure Database for PostgreSQL Flexible Server. Provisioning is unavailable.

    Args:
        region: The Azure location name.
        size: The Flexible Server SKU name.
        subscription: The Azure subscription ID.
        tier: The Flexible Server SKU tier.
    """
    return cast(zirbana.HostedServiceAzureFlexibleServer, zirbana._values.build({"builder":"azure.flexibleServer","kind":"HostedService","tag":"azure.flexibleServer"}, {"credential": credential, "region": region, "size": size, "subscription": subscription, "tier": tier}))

def virtual_network(subscription: str, resource_group: str, region: str, /, *, credential: str | None = None) -> zirbana.NetworkProviderAzureVirtualNetwork:
    return cast(zirbana.NetworkProviderAzureVirtualNetwork, zirbana._values.build({"builder":"azure.virtualNetwork","kind":"NetworkProvider","tag":"azure.virtualNetwork","arguments":["subscription","resourceGroup","region"]}, {"subscription": subscription, "resourceGroup": resource_group, "region": region, "credential": credential}))

def blob(account: str, container: str, /, *, credential: str | None = None) -> zirbana.StoreAzureBlob:
    """Existing Azure Blob Storage container for remote state. State and backups on it are unavailable.

    Args:
        account: Storage account name.
        credential: Credential variable prefix for Azure.
    """
    return cast(zirbana.StoreAzureBlob, zirbana._values.build({"builder":"azure.blob","kind":"Store","tag":"azure.blob","arguments":["account","container"]}, {"account": account, "container": container, "credential": credential}))

def dns(domain: str, /, *, adopt: str | None = None, aliases: MutableSequence[zirbana.Address] | tuple[zirbana.Address, ...] | None = None, credential: str | None = None, existing: str | None = None, protect: bool | None = None, resource_group: str, subscription: str) -> zirbana.ZoneAzureDns:
    """A public Azure DNS zone in its subscription and resource group.

    Args:
        domain: Zone domain, serialized as `zone:<domain>`.
        adopt: Native ID of an existing object to take over. The engine then manages it as one it created.
        aliases: Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
        existing: Native ID of an object to read. The engine uses it and never changes or removes it.
        protect: Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it.
    """
    return cast(zirbana.ZoneAzureDns, zirbana._values.build({"builder":"azure.dns","kind":"Zone","tag":"azure.dns","arguments":["id"],"identity":["id","zone"]}, {"id": domain, "adopt": adopt, "aliases": aliases, "credential": credential, "existing": existing, "protect": protect, "resourceGroup": resource_group, "subscription": subscription}))
