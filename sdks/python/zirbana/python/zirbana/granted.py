"""Builders of a definition and the types they take, written by `cargo xtask generate` from the schema of the definition."""

from zirbana import _values
lazy import zirbana
lazy from zirbana._values import ListOf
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

    _segment = "bucket"
    access_key_id = _values.Output[Literal["text"]]("accessKeyId")
    authority = _values.Output[Literal["text"]]("authority")
    bucket = _values.Output[Literal["text"]]("bucket")
    endpoint = _values.Output[Literal["text"]]("endpoint")
    force_path_style = _values.Output[Literal["flag"]]("forcePathStyle")
    region = _values.Output[Literal["text"]]("region")
    request_checksum_calculation = _values.Output[Literal["text"]]("requestChecksumCalculation")
    secret_access_key = _values.Output[Literal["secret"]]("secretAccessKey")
    tls = _values.Output[Literal["flag"]]("tls")


class Cache(_values.Recorded):
    """Object another environment grants, such as `studio/production/app:shop/database:db@67e55044-10b1-426f-9247-bb680e5fe0c8`. The revision after `@` names what you reviewed. A plan prints it for an address without one."""

    _segment = "cache"
    authority = _values.Output[Literal["text"]]("authority")
    host = _values.Output[Literal["text"]]("host")
    password = _values.Output[Literal["secret"]]("password")
    port = _values.Output[Literal["port"]]("port")
    prefix = _values.Output[Literal["text"]]("prefix")
    tls = _values.Output[Literal["flag"]]("tls")
    url = _values.Output[Literal["secret"]]("url")
    user = _values.Output[Literal["text"]]("user")


class Container(_values.Recorded):
    """Object another environment grants, such as `studio/production/app:shop/database:db@67e55044-10b1-426f-9247-bb680e5fe0c8`. The revision after `@` names what you reviewed. A plan prints it for an address without one."""

    _segment = "container"
    public_url = _values.Output[Literal["text"]]("publicUrl")


class Database(_values.Recorded):
    """Object another environment grants, such as `studio/production/app:shop/database:db@67e55044-10b1-426f-9247-bb680e5fe0c8`. The revision after `@` names what you reviewed. A plan prints it for an address without one."""

    _segment = "database"
    authority = _values.Output[Literal["text"]]("authority")
    database = _values.Output[Literal["text"]]("database")
    host = _values.Output[Literal["text"]]("host")
    password = _values.Output[Literal["secret"]]("password")
    pool_url = _values.Output[Literal["secret"]]("poolUrl")
    port = _values.Output[Literal["port"]]("port")
    read_url = _values.Output[Literal["secret"]]("readUrl")
    tls = _values.Output[Literal["flag"]]("tls")
    url = _values.Output[Literal["secret"]]("url")
    user = _values.Output[Literal["text"]]("user")


class Kv(_values.Recorded):
    """Object another environment grants, such as `studio/production/app:shop/database:db@67e55044-10b1-426f-9247-bb680e5fe0c8`. The revision after `@` names what you reviewed. A plan prints it for an address without one."""

    _segment = "kv"
    authority = _values.Output[Literal["text"]]("authority")
    host = _values.Output[Literal["text"]]("host")
    password = _values.Output[Literal["secret"]]("password")
    port = _values.Output[Literal["port"]]("port")
    prefix = _values.Output[Literal["text"]]("prefix")
    tls = _values.Output[Literal["flag"]]("tls")
    url = _values.Output[Literal["secret"]]("url")
    user = _values.Output[Literal["text"]]("user")


class Machine(_values.Recorded):
    """Object another environment grants, such as `studio/production/app:shop/database:db@67e55044-10b1-426f-9247-bb680e5fe0c8`. The revision after `@` names what you reviewed. A plan prints it for an address without one."""

    _segment = "machine"
    host = _values.Output[Literal["text"]]("host")


class Process(_values.Recorded):
    """Object another environment grants, such as `studio/production/app:shop/database:db@67e55044-10b1-426f-9247-bb680e5fe0c8`. The revision after `@` names what you reviewed. A plan prints it for an address without one."""

    _segment = "process"
    public_url = _values.Output[Literal["text"]]("publicUrl")



def bucket(address: str, /) -> Bucket:
    """Object another environment grants, such as `studio/production/app:shop/database:db@67e55044-10b1-426f-9247-bb680e5fe0c8`. The revision after `@` names what you reviewed. A plan prints it for an address without one."""
    return _values.build(Bucket, {"id": address})



def cache(address: str, /) -> Cache:
    """Object another environment grants, such as `studio/production/app:shop/database:db@67e55044-10b1-426f-9247-bb680e5fe0c8`. The revision after `@` names what you reviewed. A plan prints it for an address without one."""
    return _values.build(Cache, {"id": address})



def container(address: str, /) -> Container:
    """Object another environment grants, such as `studio/production/app:shop/database:db@67e55044-10b1-426f-9247-bb680e5fe0c8`. The revision after `@` names what you reviewed. A plan prints it for an address without one."""
    return _values.build(Container, {"id": address})



def database(address: str, /) -> Database:
    """Object another environment grants, such as `studio/production/app:shop/database:db@67e55044-10b1-426f-9247-bb680e5fe0c8`. The revision after `@` names what you reviewed. A plan prints it for an address without one."""
    return _values.build(Database, {"id": address})



def kv(address: str, /) -> Kv:
    """Object another environment grants, such as `studio/production/app:shop/database:db@67e55044-10b1-426f-9247-bb680e5fe0c8`. The revision after `@` names what you reviewed. A plan prints it for an address without one."""
    return _values.build(Kv, {"id": address})



def machine(address: str, /) -> Machine:
    """Object another environment grants, such as `studio/production/app:shop/database:db@67e55044-10b1-426f-9247-bb680e5fe0c8`. The revision after `@` names what you reviewed. A plan prints it for an address without one."""
    return _values.build(Machine, {"id": address})



def process(address: str, /) -> Process:
    """Object another environment grants, such as `studio/production/app:shop/database:db@67e55044-10b1-426f-9247-bb680e5fe0c8`. The revision after `@` names what you reviewed. A plan prints it for an address without one."""
    return _values.build(Process, {"id": address})
