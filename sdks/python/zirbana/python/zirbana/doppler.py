"""Builders of a definition, and the types they accept.

`zirbana-bindings` writes this file from the schema of the definition. Change a type or a description
where the schema declares it, and the form of this file in the generator's `python.rs`.
"""

from zirbana._values import Declaration, build

__all__ = ["Project", "project"]



class Project(Declaration):
    """A Doppler project named for the backend with one config per environment."""

    __slots__ = ()


def project() -> Project:
    """A Doppler project named for the backend with one config per environment."""
    return build(Project, {}, tag="doppler.project")
