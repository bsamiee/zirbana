from importlib.util import find_spec

from ingest.app_resources import proof
from lib.word import word


def main() -> None:
    print(word, proof, *filter(find_spec, ["pluggy"]))
