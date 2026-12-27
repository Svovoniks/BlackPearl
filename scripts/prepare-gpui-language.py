"""Stage the same x64 subtitle and speech components as BlackPearl.Desktop."""

import argparse
import concurrent.futures
import hashlib
import http.client
import os
from pathlib import Path
import struct
import tarfile
import tempfile
import time
import urllib.error
import urllib.request
import xml.etree.ElementTree as ET
import zipfile

ROOT = Path(__file__).resolve().parents[1]
DESKTOP = ROOT / "src/BlackPearl.Desktop"
PROJECT = ET.parse(DESKTOP / "BlackPearl.Desktop.csproj")
REVISION = PROJECT.findtext(".//TextModelRevision")
# Complete NuGet downloads, including the signature. Content hashes verified
# against the desktop packages.lock.json with NuGet.PackageArchiveReader.
CLD3 = "e752368adbf6a31cd6b8e493c47f58a06fef9b2ec8df762316c6890fe8023ab4"
TESSERACT = "2d11e0a45f8f5887d91277dd61e4b2b57423be0e06aefba432484ebc33a8a794"
ONNX = "6871ccbc97f3d5bdb4095a1dcec33aa78d56f6ed8de5980ef5fa1d9f2e7c679a"


def write(path, data):
    path.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.NamedTemporaryFile(dir=path.parent, delete=False) as tmp:
        tmp.write(data)
    os.replace(tmp.name, path)


def download(url, name):
    # Both Silero and Tesseract live on raw GitHub, which can return
    # 503 throughout the retry window. The Contents API can serve the
    # identical file at the pinned commit. fetch checks either response.
    fallback = None
    prefix = "https://raw.githubusercontent.com/"
    if url.startswith(prefix):
        owner, repo, revision, path = url[len(prefix):].split("/", 3)
        fallback = urllib.request.Request(
            f"https://api.github.com/repos/{owner}/{repo}/contents/{path}?ref={revision}",
            headers={"Accept": "application/vnd.github.raw+json"})

    for attempt in range(5):
        source = fallback if fallback and attempt % 2 else url
        try:
            with urllib.request.urlopen(source, timeout=120) as response:
                return response.read()
        except (urllib.error.URLError, TimeoutError, ConnectionError, http.client.IncompleteRead) as error:
            if isinstance(error, urllib.error.HTTPError):
                error.close()
                # The public GitHub API can rate-limit anonymous requests with
                # a 403. In that case return to the original host.
                if error.code not in (408, 429, 500, 502, 503, 504) and not (
                        source is fallback and error.code == 403):
                    raise
            if attempt == 4:
                raise
            delay = 2 ** (attempt + 1)
            print(f"Retrying {name} in {delay}s after {error}", flush=True)
            time.sleep(delay)


def fetch(path, url, digest):
    if not path.is_file():
        data = download(url, path.name)
        if hashlib.sha256(data).hexdigest() != digest:
            raise ValueError(f"Unexpected SHA-256 for {path.name}")
        write(path, data)
    data = path.read_bytes()
    if hashlib.sha256(data).hexdigest() != digest:
        raise ValueError(f"Unexpected SHA-256 for {path}")
    return data


def strip_word_list(data):
    # Match the desktop StripTextModels task. Component 19 contains the
    # language-specific LSTM dictionary, which biases the script comparison.
    count, = struct.unpack_from("<i", data)
    offsets = list(struct.unpack_from(f"<{count}q", data, 4))
    position = 4 + 8 * count
    pieces = []
    for i, start in enumerate(offsets):
        if start < 0 or i == 19:
            offsets[i] = -1
            continue
        end = next((n for n in offsets[i + 1:] if n >= 0), len(data))
        pieces.append(data[start:end])
        offsets[i] = position
        position += end - start
    return struct.pack(f"<i{count}q", count, *offsets) + b"".join(pieces)


def stage_voice(cache, media, windows):
    system = "win-x64" if windows else "linux-x64"
    model = PROJECT.findtext(".//SpeechModelName")
    url = PROJECT.findtext(".//SpeechModelUrl").replace("$(SpeechModelName)", model)
    write(media / model, fetch(cache / model, url, PROJECT.findtext(".//SpeechModelSha256")))
    url = "https://api.nuget.org/v3-flatcontainer/soundflow.extensions.webrtc.apm/1.4.0/soundflow.extensions.webrtc.apm.1.4.0.nupkg"
    fetch(cache / "apm.zip", url, PROJECT.findtext(".//EchoPackageSha256"))
    with zipfile.ZipFile(cache / "apm.zip") as package:
        file = "webrtc-apm.dll" if windows else "libwebrtc-apm.so"
        write(media / file, package.read(f"runtimes/{system}/native/{file}"))
        write(media / "LICENSE-soundflow.txt", package.read("LICENSE.md"))
        write(media / "NOTICE-soundflow.txt", package.read("SOUNDFLOW-THIRD-PARTY-NOTICES.txt"))

    url = "https://api.nuget.org/v3-flatcontainer/microsoft.ml.onnxruntime/1.31.1/microsoft.ml.onnxruntime.1.31.1.nupkg"
    fetch(cache / "onnxruntime.nupkg", url, ONNX)
    with zipfile.ZipFile(cache / "onnxruntime.nupkg") as package:
        for name in ("onnxruntime", "onnxruntime_providers_shared"):
            file = name + ".dll" if windows else "lib" + name + ".so"
            write(media / file, package.read(f"runtimes/{system}/native/{file}"))
        write(media / "LICENSE-onnxruntime.txt", package.read("LICENSE"))
        write(media / "NOTICE-onnxruntime.txt", package.read("ThirdPartyNotices.txt"))
    print(f"Verified and prepared voice components for {system}")


def stage_helpers(cache, media, windows):
    """Share the exact same pinned source inputs across native builds."""
    model = PROJECT.findtext(".//LanguageModelName")
    url = PROJECT.findtext(".//LanguageModelUrl").replace("$(LanguageModelName)", model)
    write(media / model, fetch(cache / model, url, PROJECT.findtext(".//LanguageModelSha256")))
    fetch(cache / "rnnoise-0.2.tar.gz", PROJECT.findtext(".//RnnoiseUrl"), PROJECT.findtext(".//RnnoiseSha256"))
    source = cache / "whisper.cpp-1.7.6.tar.gz"
    fetch(source, "https://codeload.github.com/ggml-org/whisper.cpp/tar.gz/refs/tags/v1.7.6",
          "166140e9a6d8a36f787a2bd77f8f44dd64874f12dd8359ff7c1f4f9acb86202e")
    with tarfile.open(source, "r:gz") as archive:
        def read(name):
            return archive.extractfile(f"whisper.cpp-1.7.6/{name}").read()

        notices = [b"whisper.cpp 1.7.6 https://github.com/ggml-org/whisper.cpp/releases/tag/v1.7.6", read("LICENSE")]
        for name, start in (("miniaudio.h", b"This software is available as a choice"),
                            ("stb_vorbis.c", b"This software is available under 2 licenses")):
            text = read("examples/" + name)
            notices.extend([name.encode(), text[text.index(start):]])
        write(media / "LICENSE-whisper-cpp.txt", b"\n".join(notices))


def stage(cache, media, windows):
    system = "win-x64" if windows else "linux-x64"
    detector = "libcld3.dll" if windows else "libcld3.so"
    name = "panlingo.languageidentification.cld3.native"
    url = f"https://api.nuget.org/v3-flatcontainer/{name}/0.8.1/{name}.0.8.1.nupkg"
    fetch(cache / "native.nupkg", url, CLD3)
    with zipfile.ZipFile(cache / "native.nupkg") as package:
        write(media / detector, package.read(f"runtimes/{system}/native/{detector}"))
        write(media / "LICENSE-CLD3.txt", package.read("LICENSE_CLD3"))
    if windows:
        url = "https://api.nuget.org/v3-flatcontainer/tesseractocr/5.5.2/tesseractocr.5.5.2.nupkg"
        fetch(cache / "tess.nupkg", url, TESSERACT)
        with zipfile.ZipFile(cache / "tess.nupkg") as package:
            for file in ("tesseract.exe", "tesseract55.dll", "leptonica-1.85.0.dll"):
                write(media / file, package.read(f"x64/{file}"))

    def model(item):
        file = item.attrib["Include"] + ".traineddata"
        url = f"https://raw.githubusercontent.com/tesseract-ocr/tessdata_fast/{REVISION}/script/{file}"
        data = fetch(cache / file, url, item.attrib["Sha256"])
        write(media / "tessdata" / file, strip_word_list(data))
        print(f"Verified and prepared {file}", flush=True)

    with concurrent.futures.ThreadPoolExecutor(max_workers=2) as pool:
        list(pool.map(model, PROJECT.findall(".//TextModel")))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("platform", choices=("linux", "windows"))
    parser.add_argument("media", type=Path)
    parser.add_argument("--cache", type=Path, default=ROOT / ".tools/language")
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--voice", action="store_true", help="Stage Silero, ONNX Runtime and WebRTC APM")
    mode.add_argument("--helpers", action="store_true", help="Stage Tiny and cache Whisper and RNNoise sources")
    args = parser.parse_args()
    prepare = stage_helpers if args.helpers else stage_voice if args.voice else stage
    prepare(args.cache, args.media, args.platform == "windows")
