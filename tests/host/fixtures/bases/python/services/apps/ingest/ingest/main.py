"""Entry of the app."""

import sys

from lib.word import word

from ingest.zirbana import proof


def main() -> None:
    """Write the package's word and the generated value."""
    sys.stdout.write(f"{word} {proof}\n")
