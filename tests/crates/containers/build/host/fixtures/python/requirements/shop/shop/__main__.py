from iniconfig import IniConfig
from shop.app_resources import proof
from shop.word import word

print(IniConfig("words", f"[shop]\nword = {word}")["shop"]["word"], proof)
