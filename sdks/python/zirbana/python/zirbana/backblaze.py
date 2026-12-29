"""Builders of a definition, and the types they accept.

`zirbana-bindings` writes this file from the schema of the definition. Change a type or a description
where the schema declares it, and the form of this file in the generator's `python.rs`.
"""

from zirbana._values import Declaration, build

__all__ = ["B2", "b2"]



class B2(Declaration):
    """Existing Backblaze B2 bucket for backups. The bucket region comes from the account credentials."""

    __slots__ = ()



def b2(bucket: str, /, *, credential: str | None = None) -> B2:
    """Existing Backblaze B2 bucket for backups. The bucket region comes from the account credentials.

    Args:
        bucket: Provider-assigned bucket name.
        credential: Credential variable prefix for the bucket's account.
    """
    return build(B2, {"bucket": bucket, "credential": credential}, tag="backblaze.b2")
