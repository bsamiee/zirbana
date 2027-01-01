"""Builders of a definition and the types they take, written by `cargo xtask generate` from the schema of the definition."""

from zirbana import _values
lazy import zirbana
lazy from zirbana._values import ListOf
lazy from collections.abc import Mapping
lazy from string.templatelib import Template
lazy from typing import Any, Literal, NotRequired, overload, TypedDict

__all__ = ["project"]



def project(project: str, config: str, /, *, token: str | None = None) -> zirbana.SecretSource:
    """Secret values of an existing Doppler project and config.

    Args:
        token: Variable holding the Doppler token. Omit to read `DOPPLER_TOKEN`.
    """
    return _values.build(
        zirbana.SecretSource,
        {"project": project, "config": config, "token": token},
        tag="doppler.project",
    )
