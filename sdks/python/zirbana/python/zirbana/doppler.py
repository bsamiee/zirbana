"""Builders of a definition and the types they take, written by `cargo xtask generate` from the schema of the definition."""

from zirbana import _values
lazy import zirbana
lazy from zirbana._lists import ListOf
lazy from collections.abc import Mapping
lazy from string.templatelib import Template
lazy from typing import Any, Literal, NotRequired, overload, TypedDict

__all__ = ["Project", "project"]


class Project(_values.Declaration):
    """Secret values of an existing Doppler project and config."""

    __slots__ = ()



def project(project: str, config: str, /, *, token: str | None = None) -> Project:
    """Secret values of an existing Doppler project and config.

    Args:
        token: Variable holding the Doppler token. Omit to read `DOPPLER_TOKEN`.
    """
    return _values.build(Project, {"project": project, "config": config, "token": token}, tag="doppler.project")
