# --- [DECLARATIONS] ---------------------------------------------------------------------

from collections.abc import MutableSequence
from typing import NotRequired, TypedDict, cast
import zirbana
import zirbana._values

__all__ = ["CloudflareTunnel", "CloudflareZone", "object_storage", "r2", "tunnel", "zone"]

class CloudflareTunnel(TypedDict):
    """Publish the route through a Cloudflare tunnel."""

    adopt: NotRequired[str]
    """Native ID of an existing object to take over. The engine then manages it as one it created."""
    aliases: NotRequired[MutableSequence[zirbana.Address] | tuple[zirbana.Address, ...]]
    """Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data."""
    cache: NotRequired[bool]
    """Enable Cloudflare caching where the origin's response permits it."""
    credential: NotRequired[str]
    """Credential prefix for the account managing this tunnel."""
    existing: NotRequired[str]
    """Native ID of an object to read. The engine uses it and never changes or removes it."""
    protect: NotRequired[bool]
    """Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it."""

class CloudflareZone(TypedDict):
    account: NotRequired[str]
    """The Cloudflare account ID. Omit it when the credential can read exactly one zone with this domain."""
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

def tunnel(*, adopt: str | None = None, aliases: MutableSequence[zirbana.Address] | tuple[zirbana.Address, ...] | None = None, cache: bool | None = None, credential: str | None = None, existing: str | None = None, protect: bool | None = None) -> zirbana.EdgeCloudflareTunnel:
    """Publish the route through a Cloudflare tunnel.

    Args:
        adopt: Native ID of an existing object to take over. The engine then manages it as one it created.
        aliases: Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
        cache: Enable Cloudflare caching where the origin's response permits it.
        credential: Credential prefix for the account managing this tunnel.
        existing: Native ID of an object to read. The engine uses it and never changes or removes it.
        protect: Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it.
    """
    return cast(zirbana.EdgeCloudflareTunnel, zirbana._values.build({"builder":"cloudflare.tunnel","kind":"Edge","tag":"cloudflare.tunnel"}, {"adopt": adopt, "aliases": aliases, "cache": cache, "credential": credential, "existing": existing, "protect": protect}))

def object_storage() -> zirbana.HostedServiceCloudflareObjectStorage:
    """Cloudflare R2 for app object storage. Provisioning is unavailable."""
    return cast(zirbana.HostedServiceCloudflareObjectStorage, zirbana._values.build({"builder":"cloudflare.objectStorage","kind":"HostedService","tag":"cloudflare.objectStorage"}, {}))

def r2(bucket: str, /, *, credential: str | None = None) -> zirbana.StoreCloudflareR2:
    """Existing Cloudflare R2 bucket. Authenticate with R2 S3 credentials.

    Args:
        bucket: Provider-assigned bucket name.
        credential: Credential variable prefix for the bucket's account.
    """
    return cast(zirbana.StoreCloudflareR2, zirbana._values.build({"builder":"cloudflare.r2","kind":"Store","tag":"cloudflare.r2","arguments":["bucket"]}, {"bucket": bucket, "credential": credential}))

def zone(domain: str, /, *, account: str | None = None, adopt: str | None = None, aliases: MutableSequence[zirbana.Address] | tuple[zirbana.Address, ...] | None = None, credential: str | None = None, existing: str | None = None, protect: bool | None = None) -> zirbana.ZoneCloudflareZone:
    """Cloudflare zone located by exact domain and optional account.

    Args:
        domain: Zone domain, serialized as `zone:<domain>`.
        account: The Cloudflare account ID. Omit it when the credential can read exactly one zone with this domain.
        adopt: Native ID of an existing object to take over. The engine then manages it as one it created.
        aliases: Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
        existing: Native ID of an object to read. The engine uses it and never changes or removes it.
        protect: Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `false` to release it.
    """
    return cast(zirbana.ZoneCloudflareZone, zirbana._values.build({"builder":"cloudflare.zone","kind":"Zone","tag":"cloudflare.zone","arguments":["id"],"identity":["id","zone"]}, {"id": domain, "account": account, "adopt": adopt, "aliases": aliases, "credential": credential, "existing": existing, "protect": protect}))
