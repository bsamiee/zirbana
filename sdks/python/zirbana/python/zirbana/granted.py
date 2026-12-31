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
    "Bucket",
    "Cache",
    "Container",
    "Database",
    "Kv",
    "Machine",
    "Process",
    "bucket",
    "cache",
    "container",
    "database",
    "kv",
    "machine",
    "process",
]


class Bucket(_values.Recorded):
    """Object another environment grants, such as `studio/production/app:shop/database:db@67e55044-10b1-426f-9247-bb680e5fe0c8`. The revision after `@` names what you reviewed. A plan prints it for an address without one."""

    __slots__ = ()
    _segment = "bucket"

    @property
    def access_key_id(self) -> zirbana.Field[Literal["text"]]:
        return zirbana.Field(self, "accessKeyId")

    @property
    def authority(self) -> zirbana.Field[Literal["text"]]:
        return zirbana.Field(self, "authority")

    @property
    def bucket(self) -> zirbana.Field[Literal["text"]]:
        return zirbana.Field(self, "bucket")

    @property
    def endpoint(self) -> zirbana.Field[Literal["text"]]:
        return zirbana.Field(self, "endpoint")

    @property
    def force_path_style(self) -> zirbana.Field[Literal["flag"]]:
        return zirbana.Field(self, "forcePathStyle")

    @property
    def region(self) -> zirbana.Field[Literal["text"]]:
        return zirbana.Field(self, "region")

    @property
    def request_checksum_calculation(self) -> zirbana.Field[Literal["text"]]:
        return zirbana.Field(self, "requestChecksumCalculation")

    @property
    def secret_access_key(self) -> zirbana.Field[Literal["secret"]]:
        return zirbana.Field(self, "secretAccessKey")

    @property
    def tls(self) -> zirbana.Field[Literal["flag"]]:
        return zirbana.Field(self, "tls")


def bucket(address: str, /) -> Bucket:
    """Object another environment grants, such as `studio/production/app:shop/database:db@67e55044-10b1-426f-9247-bb680e5fe0c8`. The revision after `@` names what you reviewed. A plan prints it for an address without one."""
    return _values.build(Bucket, {"address": address}, reference=address)


class Cache(_values.Recorded):
    """Object another environment grants, such as `studio/production/app:shop/database:db@67e55044-10b1-426f-9247-bb680e5fe0c8`. The revision after `@` names what you reviewed. A plan prints it for an address without one."""

    __slots__ = ()
    _segment = "cache"

    @property
    def authority(self) -> zirbana.Field[Literal["text"]]:
        return zirbana.Field(self, "authority")

    @property
    def host(self) -> zirbana.Field[Literal["text"]]:
        return zirbana.Field(self, "host")

    @property
    def password(self) -> zirbana.Field[Literal["secret"]]:
        return zirbana.Field(self, "password")

    @property
    def port(self) -> zirbana.Field[Literal["port"]]:
        return zirbana.Field(self, "port")

    @property
    def prefix(self) -> zirbana.Field[Literal["text"]]:
        return zirbana.Field(self, "prefix")

    @property
    def tls(self) -> zirbana.Field[Literal["flag"]]:
        return zirbana.Field(self, "tls")

    @property
    def url(self) -> zirbana.Field[Literal["secret"]]:
        return zirbana.Field(self, "url")

    @property
    def user(self) -> zirbana.Field[Literal["text"]]:
        return zirbana.Field(self, "user")


def cache(address: str, /) -> Cache:
    """Object another environment grants, such as `studio/production/app:shop/database:db@67e55044-10b1-426f-9247-bb680e5fe0c8`. The revision after `@` names what you reviewed. A plan prints it for an address without one."""
    return _values.build(Cache, {"address": address}, reference=address)


class Container(_values.Recorded):
    """Object another environment grants, such as `studio/production/app:shop/database:db@67e55044-10b1-426f-9247-bb680e5fe0c8`. The revision after `@` names what you reviewed. A plan prints it for an address without one."""

    __slots__ = ()
    _segment = "container"

    @property
    def public_url(self) -> zirbana.Field[Literal["text"]]:
        return zirbana.Field(self, "publicUrl")


def container(address: str, /) -> Container:
    """Object another environment grants, such as `studio/production/app:shop/database:db@67e55044-10b1-426f-9247-bb680e5fe0c8`. The revision after `@` names what you reviewed. A plan prints it for an address without one."""
    return _values.build(Container, {"address": address}, reference=address)


class Database(_values.Recorded):
    """Object another environment grants, such as `studio/production/app:shop/database:db@67e55044-10b1-426f-9247-bb680e5fe0c8`. The revision after `@` names what you reviewed. A plan prints it for an address without one."""

    __slots__ = ()
    _segment = "database"

    @property
    def authority(self) -> zirbana.Field[Literal["text"]]:
        return zirbana.Field(self, "authority")

    @property
    def database(self) -> zirbana.Field[Literal["text"]]:
        return zirbana.Field(self, "database")

    @property
    def host(self) -> zirbana.Field[Literal["text"]]:
        return zirbana.Field(self, "host")

    @property
    def password(self) -> zirbana.Field[Literal["secret"]]:
        return zirbana.Field(self, "password")

    @property
    def pool_url(self) -> zirbana.Field[Literal["secret"]]:
        return zirbana.Field(self, "poolUrl")

    @property
    def port(self) -> zirbana.Field[Literal["port"]]:
        return zirbana.Field(self, "port")

    @property
    def read_url(self) -> zirbana.Field[Literal["secret"]]:
        return zirbana.Field(self, "readUrl")

    @property
    def tls(self) -> zirbana.Field[Literal["flag"]]:
        return zirbana.Field(self, "tls")

    @property
    def url(self) -> zirbana.Field[Literal["secret"]]:
        return zirbana.Field(self, "url")

    @property
    def user(self) -> zirbana.Field[Literal["text"]]:
        return zirbana.Field(self, "user")


def database(address: str, /) -> Database:
    """Object another environment grants, such as `studio/production/app:shop/database:db@67e55044-10b1-426f-9247-bb680e5fe0c8`. The revision after `@` names what you reviewed. A plan prints it for an address without one."""
    return _values.build(Database, {"address": address}, reference=address)


class Kv(_values.Recorded):
    """Object another environment grants, such as `studio/production/app:shop/database:db@67e55044-10b1-426f-9247-bb680e5fe0c8`. The revision after `@` names what you reviewed. A plan prints it for an address without one."""

    __slots__ = ()
    _segment = "kv"

    @property
    def authority(self) -> zirbana.Field[Literal["text"]]:
        return zirbana.Field(self, "authority")

    @property
    def host(self) -> zirbana.Field[Literal["text"]]:
        return zirbana.Field(self, "host")

    @property
    def password(self) -> zirbana.Field[Literal["secret"]]:
        return zirbana.Field(self, "password")

    @property
    def port(self) -> zirbana.Field[Literal["port"]]:
        return zirbana.Field(self, "port")

    @property
    def prefix(self) -> zirbana.Field[Literal["text"]]:
        return zirbana.Field(self, "prefix")

    @property
    def tls(self) -> zirbana.Field[Literal["flag"]]:
        return zirbana.Field(self, "tls")

    @property
    def url(self) -> zirbana.Field[Literal["secret"]]:
        return zirbana.Field(self, "url")

    @property
    def user(self) -> zirbana.Field[Literal["text"]]:
        return zirbana.Field(self, "user")


def kv(address: str, /) -> Kv:
    """Object another environment grants, such as `studio/production/app:shop/database:db@67e55044-10b1-426f-9247-bb680e5fe0c8`. The revision after `@` names what you reviewed. A plan prints it for an address without one."""
    return _values.build(Kv, {"address": address}, reference=address)


class Machine(_values.Recorded):
    """Object another environment grants, such as `studio/production/app:shop/database:db@67e55044-10b1-426f-9247-bb680e5fe0c8`. The revision after `@` names what you reviewed. A plan prints it for an address without one."""

    __slots__ = ()
    _segment = "machine"

    @property
    def host(self) -> zirbana.Field[Literal["text"]]:
        return zirbana.Field(self, "host")


def machine(address: str, /) -> Machine:
    """Object another environment grants, such as `studio/production/app:shop/database:db@67e55044-10b1-426f-9247-bb680e5fe0c8`. The revision after `@` names what you reviewed. A plan prints it for an address without one."""
    return _values.build(Machine, {"address": address}, reference=address)


class Process(_values.Recorded):
    """Object another environment grants, such as `studio/production/app:shop/database:db@67e55044-10b1-426f-9247-bb680e5fe0c8`. The revision after `@` names what you reviewed. A plan prints it for an address without one."""

    __slots__ = ()
    _segment = "process"

    @property
    def public_url(self) -> zirbana.Field[Literal["text"]]:
        return zirbana.Field(self, "publicUrl")


def process(address: str, /) -> Process:
    """Object another environment grants, such as `studio/production/app:shop/database:db@67e55044-10b1-426f-9247-bb680e5fe0c8`. The revision after `@` names what you reviewed. A plan prints it for an address without one."""
    return _values.build(Process, {"address": address}, reference=address)
