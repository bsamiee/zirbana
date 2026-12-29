from importlib.util import find_spec

from geo import word
from iniconfig import IniConfig
from shop.app_resources import proof


def main() -> None:
    print(IniConfig("words", f"[shop]\nword = {word}")["shop"]["word"], proof, *filter(find_spec, ["pluggy"]))
