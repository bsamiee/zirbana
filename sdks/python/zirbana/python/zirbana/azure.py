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

__all__ = [
    "Blob",
    "Dns",
    "Files",
    "FlexibleServer",
    "Image",
    "ImageId",
    "ImageMarketplace",
    "ImageMarketplaceFields",
    "KeyVault",
    "Launch",
    "Redundancy",
    "Security",
    "VirtualMachine",
    "VirtualNetwork",
    "blob",
    "dns",
    "files",
    "flexible_server",
    "key_vault",
    "virtual_machine",
    "virtual_network",
]


type Image = ImageId | ImageMarketplace
"""An Azure image resource ID or a version of a platform image."""


class ImageId(TypedDict, closed=True):
    id: str


class ImageMarketplace(TypedDict, closed=True):
    marketplace: ImageMarketplaceFields


class ImageMarketplaceFields(TypedDict, closed=True):
    publisher: str
    offer: str
    sku: str
    version: str


class Launch(TypedDict, closed=True):
    """Image and network of a virtual machine to create."""

    image: Image
    networkInterface: NotRequired[str]
    """The ARM resource ID of an existing network interface. Omit when a declared subnet assigns this machine."""
    security: NotRequired[Security]
    """Security type. Omit to let Azure choose Trusted Launch where image and size allow it."""


type Redundancy = Literal["zone", "local"]
"""Copies of an Azure share within its region."""


type Security = Literal["standard", "trusted-launch"]
"""`trusted-launch` starts with Secure Boot and a virtual TPM. `standard` has neither, for unsigned drivers and for machine images."""


class VirtualMachine(_values.Declaration):
    """An Azure virtual machine in a subscription and location. Without `launch`, the plan prices the offering and creates nothing."""

    __slots__ = ()


def virtual_machine(
    *,
    subscription: str,
    region: str,
    size: str,
    credential: str | None = None,
    launch: Launch | None = None,
    resource_group: str | None = None,
    zone: str | None = None,
) -> VirtualMachine:
    """An Azure virtual machine in a subscription and location. Without `launch`, the plan prices the offering and creates nothing.

    Args:
        subscription: The Azure subscription ID.
        region: The Azure location name.
        size: The virtual machine SKU name.
        credential: Credential variable prefix for Azure.
        launch: Image and network of the virtual machine to create.
        resource_group: Resource group for the machine and the objects created with it. Required with `launch`.
        zone: A logical Availability Zone within the location. Omit it to discover the regional and zonal offerings.
    """
    return _values.build(
        VirtualMachine,
        {
            "subscription": subscription,
            "region": region,
            "size": size,
            "credential": credential,
            "launch": launch,
            "resourceGroup": resource_group,
            "zone": zone,
        },
        tag="azure.virtualMachine",
    )


class Files(_values.Declaration):
    """Azure Files share with NFS in a subscription and location."""

    __slots__ = ()


def files(
    *,
    subscription: str,
    region: str,
    resource_group: str,
    adopt: str | None = None,
    credential: str | None = None,
    existing: str | None = None,
    iops: int | None = None,
    mark: str | None = None,
    redundancy: Redundancy | None = None,
    size: zirbana.Size | None = None,
    subnet: str | None = None,
    throughput: int | None = None,
) -> Files:
    """Azure Files share with NFS in a subscription and location.

    Args:
        subscription: The Azure subscription ID.
        region: The Azure location name.
        resource_group: Resource group of the share.
        adopt: Native ID of an existing object to take over. The engine then manages it as one it created.
        credential: Credential variable prefix for Azure.
        existing: Native ID of an object to read. The engine uses it and never changes or removes it.
        iops: Provisioned IOPS. Omit to use what Azure recommends for the size.
        mark: UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused.
        redundancy: Where Azure keeps copies of the files. Defaults to `zone`.
        size: Capacity. Required for a new share. A larger size grows it.
        subnet: The ARM resource ID of an existing subnet for the private endpoint of the share. Leave it out when a declared subnet lists the machines that mount it.
        throughput: Provisioned throughput in MiB per second. Omit to use what Azure recommends for the size.
    """
    return _values.build(
        Files,
        {
            "subscription": subscription,
            "region": region,
            "resourceGroup": resource_group,
            "adopt": adopt,
            "credential": credential,
            "existing": existing,
            "iops": iops,
            "mark": mark,
            "redundancy": redundancy,
            "size": size,
            "subnet": subnet,
            "throughput": throughput,
        },
        tag="azure.files",
    )


class FlexibleServer(_values.Declaration):
    """Azure Database for PostgreSQL Flexible Server. Servers take queues and streams from PostgreSQL 19. New ones require databases without extensions and schema files."""

    __slots__ = ()


def flexible_server(
    *,
    subscription: str,
    region: str,
    resource_group: str,
    tier: str,
    size: str,
    admits: ListOf[zirbana.Admission] | None = None,
    credential: str | None = None,
) -> FlexibleServer:
    """Azure Database for PostgreSQL Flexible Server. Servers take queues and streams from PostgreSQL 19. New ones require databases without extensions and schema files.

    Args:
        subscription: The Azure subscription ID.
        region: The Azure location name.
        resource_group: Resource group of the server.
        tier: The Flexible Server SKU tier.
        size: The Flexible Server SKU name.
        admits: Who connects to the server beside the machines of the apps it serves: IPv4 ranges, and `runner` for the computer that applies. Omit to admit those machines alone.
    """
    return _values.build(
        FlexibleServer,
        {
            "subscription": subscription,
            "region": region,
            "resourceGroup": resource_group,
            "tier": tier,
            "size": size,
            "admits": admits,
            "credential": credential,
        },
        tag="azure.flexibleServer",
    )


class VirtualNetwork(_values.Declaration):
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
    return _values.build(
        VirtualNetwork,
        {"subscription": subscription, "resourceGroup": resource_group, "region": region, "credential": credential},
        tag="azure.virtualNetwork",
    )


class KeyVault(_values.Declaration):
    """An Azure Key Vault secret holding a JSON object of string values."""

    __slots__ = ()


def key_vault(vault: str, secret: str, /, *, credential: str | None = None, version: str | None = None) -> KeyVault:
    """An Azure Key Vault secret holding a JSON object of string values.

    Args:
        credential: Credential variable prefix. Omit to allow the machine's Azure identity.
        version: Version identifier. Omit to read the current version.
    """
    return _values.build(
        KeyVault,
        {"vault": vault, "secret": secret, "credential": credential, "version": version},
        tag="azure.keyVault",
    )


class Blob(_values.Declaration):
    """Existing Azure Blob Storage container."""

    __slots__ = ()


def blob(account: str, container: str, /, *, credential: str | None = None) -> Blob:
    """Existing Azure Blob Storage container.

    Args:
        account: Storage account name.
        credential: Credential variable prefix for Azure.
    """
    return _values.build(
        Blob,
        {"account": account, "container": container, "credential": credential},
        tag="azure.blob",
    )


class Dns(_values.Declaration):
    """A public Azure DNS zone in its subscription and resource group."""

    __slots__ = ()


def dns(
    domain: str,
    /,
    *,
    subscription: str,
    resource_group: str,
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
    return _values.build(
        Dns,
        {
            "id": f"zone:{domain}",
            "subscription": subscription,
            "resourceGroup": resource_group,
            "adopt": adopt,
            "aliases": aliases,
            "credential": credential,
            "existing": existing,
            "mark": mark,
            "protect": protect,
        },
        tag="azure.dns",
    )
