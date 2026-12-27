"""Offline checks for the shared Windows/Linux media download path."""

import hashlib
import io
from pathlib import Path
import runpy
import tempfile
import unittest
from unittest.mock import patch
import urllib.error

script = runpy.run_path(str(Path(__file__).with_name("prepare-gpui-language.py")))
project = script["PROJECT"]
speech = project.findtext(".//SpeechModelName")
voice = project.findtext(".//SpeechModelUrl").replace("$(SpeechModelName)", speech)
ocr = f"https://raw.githubusercontent.com/tesseract-ocr/tessdata_fast/{script['REVISION']}/script/Latin.traineddata"
payload = b"pinned model"
digest = hashlib.sha256(payload).hexdigest()


def error(status):
    return urllib.error.HTTPError("", status, "unavailable", {}, None)


class DownloadTests(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.path = Path(folder.name) / "model"

    @patch("time.sleep")
    @patch("urllib.request.urlopen")
    def test_pinned_model_fallback(self, get, sleep):
        for raw in (voice, ocr):
            with self.subTest(raw=raw):
                get.reset_mock()
                get.side_effect = [error(503), io.BytesIO(payload)]
                self.assertEqual(script["fetch"](self.path, raw, digest), payload)
                self.assertEqual(script["fetch"](self.path, raw, digest), payload)
                self.assertEqual(get.call_count, 2, "cache hit must not download again")
                self.assertEqual(get.call_args_list[0].args[0], raw)
                request = get.call_args.args[0]
                _, _, _, owner, repo, revision, path = raw.split("/", 6)
                self.assertEqual(request.full_url,
                                 f"https://api.github.com/repos/{owner}/{repo}/contents/{path}?ref={revision}")
                self.assertEqual(request.get_header("Accept"), "application/vnd.github.raw+json")
                self.path.unlink()

    @patch("time.sleep")
    @patch("urllib.request.urlopen")
    def test_rate_limit_returns_to_raw(self, get, sleep):
        get.side_effect = [error(503), error(403), io.BytesIO(payload)]
        self.assertEqual(script["fetch"](self.path, voice, digest), payload)
        self.assertEqual(get.call_args.args[0], voice)
        self.assertEqual([call.args[0] for call in sleep.call_args_list], [2, 4])

    @patch("time.sleep")
    @patch("urllib.request.urlopen")
    def test_reject_corrupt_fallback(self, get, sleep):
        get.side_effect = [error(503), io.BytesIO(b"wrong")]
        with self.assertRaisesRegex(ValueError, "Unexpected SHA-256"):
            script["fetch"](self.path, voice, digest)
        self.assertFalse(self.path.exists())

    @patch("time.sleep")
    @patch("urllib.request.urlopen")
    def test_other_hosts_retry_in_place(self, get, sleep):
        url = project.findtext(".//RnnoiseUrl")
        get.side_effect = [error(503), io.BytesIO(payload)]
        self.assertEqual(script["fetch"](self.path, url, digest), payload)
        self.assertEqual([call.args[0] for call in get.call_args_list], [url, url])


if __name__ == "__main__":
    unittest.main()
