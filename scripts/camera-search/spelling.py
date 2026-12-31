"""Rebuild the offline camera spelling word lists from pinned FrequencyWords data."""
import gzip
import hashlib
from pathlib import Path
import urllib.request

REVISION = "525f9b560de45753a5ea01069454e72e9aa541c6"
SOURCES = {
    "en": "5351ff405b1126ef555791dd4d9798a48e3e9a501a9fc481a9da957752cfb458",
    "ru": "6095f507cc167488ec66ada5a85ac50433503a08ad24a07c6eabdf54352c4e7f",
}
OUTPUT = Path(__file__).resolve().parents[2] / "src/BlackPearl.Gpui/src/library/camera/search/words.gz"


def words(language, data):
    # Keep frequency order. Omit counts, punctuation, mixed scripts and short tokens.
    alphabet = "abcdefghijklmnopqrstuvwxyz" if language == "en" else "абвгдеёжзийклмнопрстуфхцчшщъыьэюя"
    for line in data.decode().splitlines():
        word = line.split()[0]
        if 3 <= len(word) <= 24 and all(c in alphabet for c in word):
            yield word


if __name__ == "__main__":
    entries = []
    for language, digest in SOURCES.items():
        url = f"https://raw.githubusercontent.com/hermitdave/FrequencyWords/{REVISION}/content/2018/{language}/{language}_50k.txt"
        with urllib.request.urlopen(url, timeout=60) as response:
            data = response.read()
        if hashlib.sha256(data).hexdigest() != digest:
            raise ValueError(f"Unexpected {language} dictionary")
        entries.extend(words(language, data))
    OUTPUT.write_bytes(gzip.compress("\n".join(entries).encode(), compresslevel=9, mtime=0))
