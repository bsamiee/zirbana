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

__all__ = ["ObjectStorage", "R2", "Tunnel", "Zone", "object_storage", "r2", "tunnel", "zone"]


class Tunnel(_values.Declaration):
    """Publish the route through a Cloudflare tunnel."""

    __slots__ = ()


def tunnel(
    *,
    adopt: str | None = None,
    aliases: ListOf[zirbana.Address] | None = None,
    cache: bool | None = None,
    credential: str | None = None,
    existing: str | None = None,
    mark: str | None = None,
    protect: bool | None = None,
) -> Tunnel:
    """Publish the route through a Cloudflare tunnel.

    Args:
        adopt: Native ID of an existing object to take over. The engine then manages it as one it created.
        aliases: Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
        cache: Enable Cloudflare caching where the origin's response permits it.
        credential: Credential prefix for the account managing this tunnel.
        existing: Native ID of an object to read. The engine uses it and never changes or removes it.
        mark: UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused.
        protect: Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `False` to release it.
    """
    return _values.build(
        Tunnel,
        {
            "adopt": adopt,
            "aliases": aliases,
            "cache": cache,
            "credential": credential,
            "existing": existing,
            "mark": mark,
            "protect": protect,
        },
        tag="cloudflare.tunnel",
    )


class ObjectStorage(_values.Declaration):
    """Cloudflare R2 for app object storage. Provisioning is unavailable."""

    __slots__ = ()


def object_storage() -> ObjectStorage:
    """Cloudflare R2 for app object storage. Provisioning is unavailable."""
    return _values.build(ObjectStorage, {}, tag="cloudflare.objectStorage")


class R2(_values.Declaration):
    """Existing Cloudflare R2 bucket. Authenticate with R2 S3 credentials."""

    __slots__ = ()


def r2(bucket: str, /, *, credential: str | None = None) -> R2:
    """Existing Cloudflare R2 bucket. Authenticate with R2 S3 credentials.

    Args:
        bucket: Provider-assigned bucket name.
        credential: Credential variable prefix for the bucket's account.
    """
    return _values.build(R2, {"bucket": bucket, "credential": credential}, tag="cloudflare.r2")


class Zone(_values.Declaration):
    """Cloudflare zone located by exact domain and optional account."""

    __slots__ = ()


def zone(
    domain: str,
    /,
    *,
    account: str | None = None,
    adopt: str | None = None,
    aliases: ListOf[zirbana.Address] | None = None,
    credential: str | None = None,
    existing: str | None = None,
    mark: str | None = None,
    protect: bool | None = None,
) -> Zone:
    """Cloudflare zone located by exact domain and optional account.

    Args:
        domain: Domain of the zone. The document writes it as `zone:<domain>`.
        account: The Cloudflare account ID. Omit it when the credential can read exactly one zone with this domain.
        adopt: Native ID of an existing object to take over. The engine then manages it as one it created.
        aliases: Former addresses of this declaration, such as `app:shop/database:orders`. A rename keeps the recorded object and its data.
        existing: Native ID of an object to read. The engine uses it and never changes or removes it.
        mark: UUID in the `owning-request` mark of the object under `adopt`, to take it back after the state that recorded it was lost. An object under another mark is refused.
        protect: Refuse to dispose of the recorded object and everything it contains. Protection outlasts the declaration. Apply `False` to release it.
    """
    return _values.build(
        Zone,
        {
            "id": f"zone:{domain}",
            "account": account,
            "adopt": adopt,
            "aliases": aliases,
            "credential": credential,
            "existing": existing,
            "mark": mark,
            "protect": protect,
        },
        tag="cloudflare.zone",
    )
