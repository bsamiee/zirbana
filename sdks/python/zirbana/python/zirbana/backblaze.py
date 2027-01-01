"""Builders of a definition and the types they take, written by `cargo xtask generate` from the schema of the definition."""

from zirbana import _values
lazy import zirbana
lazy from zirbana._values import ListOf
lazy from collections.abc import Mapping
lazy from string.templatelib import Template
lazy from typing import Any, Literal, NotRequired, overload, TypedDict

__all__ = ["b2"]



def b2(bucket: str, /, *, credential: str | None = None) -> zirbana.Store:
    """Existing Backblaze B2 bucket for backups. The bucket region comes from the account credentials.

    Args:
        bucket: Provider-assigned bucket name.
        credential: Credential variable prefix for the bucket's account.
    """
    return _values.build(zirbana.Store, {"bucket": bucket, "credential": credential}, tag="backblaze.b2")
