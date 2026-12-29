"""Builders of a definition, and the types they accept.

`zirbana-bindings` writes this file from the schema of the definition. Change a type or a description
where the schema declares it, and the form of this file in the generator's `python.rs`.
"""

from zirbana._values import Declaration, build

__all__ = ["Project", "project"]



class Project(Declaration):
    """Secret values of an existing Doppler project and config."""

    __slots__ = ()


def project(project: str, config: str, /, *, token: str | None = None) -> Project:
    """Secret values of an existing Doppler project and config.

    Args:
        token: Variable holding the Doppler token. Omit to read `DOPPLER_TOKEN`.
    """
    return build(Project, {"project": project, "config": config, "token": token}, tag="doppler.project")
