"""Builders of a definition, and the types they accept.

`zirbana-bindings` writes this file from the schema of the definition. Change a type or a description
where the schema declares it, and the form of this file in the generator's `python.rs`.
"""

from typing import TypedDict
from zirbana._values import Declaration, build
import zirbana

lazy from typing import Literal, NotRequired
lazy from zirbana._lists import ListOf

__all__ = [
    "Blob",
    "Dns",
    "FlexibleServer",
    "Image",
    "ImageId",
    "ImageMarketplace",
    "ImageMarketplaceMarketplace",
    "KeyVault",
    "Launch",
    "Security",
    "VirtualMachine",
    "VirtualNetwork",
    "blob",
    "dns",
    "flexible_server",
    "key_vault",
    "virtual_machine",
    "virtual_network",
]



type Image = ImageId | ImageMarketplace
"""An Azure image resource ID or a version of a platform image."""


class ImageId(TypedDict):
    id: str


class ImageMarketplace(TypedDict):
    marketplace: ImageMarketplaceMarketplace


class ImageMarketplaceMarketplace(TypedDict):
    offer: str
    publisher: str
    sku: str
    version: str


class Launch(TypedDict):
    """Image and network of a virtual machine to create."""

    image: Image
    networkInterface: NotRequired[str]
    """The ARM resource ID of an existing network interface. Omit when a declared subnet assigns this machine."""
    security: NotRequired[Security]
    """Security type. Omit to let Azure choose Trusted Launch where image and size allow it."""


type Security = Literal["standard", "trusted-launch"]
"""`trusted-launch` starts with Secure Boot and a virtual TPM. `standard` has neither, for unsigned drivers and for machine images."""


class VirtualMachine(Declaration):
    """An Azure virtual machine in a subscription and location. Without `launch`, the plan prices the offering and creates nothing."""

    __slots__ = ()



def virtual_machine(
    *,
    region: str,
    size: str,
    subscription: str,
    credential: str | None = None,
    launch: Launch | None = None,
    resource_group: str | None = None,
    zone: str | None = None,
) -> VirtualMachine:
    """An Azure virtual machine in a subscription and location. Without `launch`, the plan prices the offering and creates nothing.

    Args:
        region: The Azure location name.
        size: The virtual machine SKU name.
        subscription: The Azure subscription ID.
        credential: Credential variable prefix for Azure.
        launch: Image and network of the virtual machine to create.
        resource_group: Resource group for the machine and the objects created with it. Required with `launch`.
        zone: A logical Availability Zone within the location. Omit it to discover the regional and zonal offerings.
    """
    return build(
        VirtualMachine,
        {
            "region": region,
            "size": size,
            "subscription": subscription,
            "credential": credential,
            "launch": launch,
            "resourceGroup": resource_group,
            "zone": zone,
        },
        tag="azure.virtualMachine",
    )


class FlexibleServer(Declaration):
    """Azure Database for PostgreSQL Flexible Server. New servers require databases without extensions, schema files, queues or streams."""

    __slots__ = ()



def flexible_server(
    *,
    region: str,
    resource_group: str,
    size: str,
    subscription: str,
    tier: str,
    admits: ListOf[zirbana.Admission] | None = None,
    credential: str | None = None,
) -> FlexibleServer:
    """Azure Database for PostgreSQL Flexible Server. New servers require databases without extensions, schema files, queues or streams.

    Args:
        region: The Azure location name.
        resource_group: Resource group of the server.
        size: The Flexible Server SKU name.
        subscription: The Azure subscription ID.
        tier: The Flexible Server SKU tier.
        admits: Who connects to the server beside the machines of the apps it serves: IPv4 ranges, and `runner` for the computer that applies. Omit to admit those machines alone.
    """
    return build(
        FlexibleServer,
        {
            "region": region,
            "resourceGroup": resource_group,
            "size": size,
            "subscription": subscription,
            "tier": tier,
            "admits": admits,
            "credential": credential,
        },
        tag="azure.flexibleServer",
    )


class VirtualNetwork(Declaration):
    """Azure virtual network in one region of a resource group."""

    __slots__ = ()



def virtual_network(
    subscription: str,
    resource_group: str,
    region: str,
    /,
    *,
    credential: str | None = None,
) -> VirtualNetwork:
    """Azure virtual network in one region of a resource group."""
    return build(
        VirtualNetwork,
        {"subscription": subscription, "resourceGroup": resource_group, "region": region, "credential": credential},
        tag="azure.virtualNetwork",
    )


class KeyVault(Declaration):
    """An Azure Key Vault secret holding a JSON object of string values."""

    __slots__ = ()



def key_vault(vault: str, secret: str, /, *, credential: str | None = None, version: str | None = None) -> KeyVault:
    """An Azure Key Vault secret holding a JSON object of string values.

    Args:
        credential: Credential variable prefix. Omit to allow the machine's Azure identity.
        version: Version identifier. Omit to read the current version.
    """
    return build(
        KeyVault,
        {"vault": vault, "secret": secret, "credential": credential, "version": version},
        tag="azure.keyVault",
    )


class Blob(Declaration):
    """Existing Azure Blob Storage container."""

    __slots__ = ()



def blob(account: str, container: str, /, *, credential: str | None = None) -> Blob:
    """Existing Azure Blob Storage container.

    Args:
        account: Storage account name.
        credential: Credential variable prefix for Azure.
    """
    return build(Blob, {"account": account, "container": container, "credential": credential}, tag="azure.blob")


class Dns(Declaration):
    """A public Azure DNS zone in its subscription and resource group."""

    __slots__ = ()



def dns(
    domain: str,
    /,
    *,
    resource_group: str,
    subscription: str,
    adopt: str | None = None,
    aliases: ListOf[zirbana.Address] | None = None,
    credential: str | None = None,
    existing: str | None = None,
    mark: str | None = None,
    protect: bool | None = None,
) -> Dns:
    """A public Azure DNS zone in its subscription and resource group.

    Args:
        domain: Domain of the zone. The document writes it as `zone:<domain>`.
        adopt: Native ID of an existing object to take over. The engine then manages it as one it created.
        aliases: Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
        existing: Native ID of an object to read. The engine uses it and never changes or removes it.
        mark: UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused.
        protect: Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `False` to release it.
    """
    return build(
        Dns,
        {
            "id": f"zone:{domain}",
            "resourceGroup": resource_group,
            "subscription": subscription,
            "adopt": adopt,
            "aliases": aliases,
            "credential": credential,
            "existing": existing,
            "mark": mark,
            "protect": protect,
        },
        tag="azure.dns",
    )
