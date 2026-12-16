import tempfile
import unittest
import zipfile
from pathlib import Path

import quickextract as q


class SignatureTests(unittest.TestCase):
    def test_archive_signatures(self):
        self.assertEqual(q.detect_archive_bytes(b"PK\x03\x04abc"), "zip")
        self.assertEqual(q.detect_archive_bytes(b"7z\xbc\xaf'\x1c"), "7z")
        self.assertEqual(q.detect_archive_bytes(b"Rar!\x1a\x07\x01\x00"), "rar")
        self.assertIsNone(q.detect_archive_bytes(b"ordinary text"))

    def test_media_signatures(self):
        self.assertEqual(q.media_ext_bytes(b"GIF89a" + b"\0" * 16, "图片"), ".gif")
        self.assertEqual(q.media_ext_bytes(b"\x89PNG\r\n\x1a\n", "图片"), ".png")
        self.assertEqual(q.media_ext_bytes(b"\x00\x00\x00\x18ftypisom", "视频"), ".mp4")
        self.assertIsNone(q.media_ext_bytes(b"text", "图片"))
        self.assertIsNone(q.media_ext_bytes(b"PK\\x03\\x04fakezip", "图片"))

    def test_safe_paths(self):
        with self.assertRaises(ValueError):
            q.safe_relative("../../evil.txt")
        with self.assertRaises(ValueError):
            q.safe_relative("C:\\Windows\\evil.txt")
        self.assertEqual(q.safe_relative("folder\\nested\\x.gif").as_posix(), "folder/nested/x.gif")

    def test_media_keeps_original_extension_after_signature_classification(self):
        with tempfile.TemporaryDirectory() as d:
            root = Path(d)
            inp, out = root / "in", root / "out"
            inp.mkdir()
            with zipfile.ZipFile(inp / "outer.bin", "w") as z:
                z.writestr("album/photo.jpg", b"GIF89a" + b"data")
            proc = q.Processor(inp, out, "", "图片", False, False,
                               {"max_depth": 4, "max_files": 100, "max_total_mb": 10,
                                "timeout_seconds": 10, "keep_nonmatching": True, "engine": "auto"},
                               lambda _: None, __import__("threading").Event())
            proc.run()
            self.assertTrue((out / "album" / "photo.jpg").is_file())
            self.assertFalse((out / "album" / "photo.gif").exists())

    def test_nested_archives_preserve_paths_and_names(self):
        with tempfile.TemporaryDirectory() as d:
            root = Path(d)
            inp, out = root / "in", root / "out"
            inp.mkdir()
            payload = b"GIF89a" + b"demo"
            inner_bytes = root / "inner.zip"
            with zipfile.ZipFile(inner_bytes, "w", zipfile.ZIP_DEFLATED) as z:
                z.writestr("album/sub/picture.weird", payload)
            with zipfile.ZipFile(inp / "outer.png", "w", zipfile.ZIP_STORED) as z:
                z.write(inner_bytes, "branch/inner.123")
            proc = q.Processor(inp, out, "", "图片", False, False,
                               {"max_depth": 4, "max_files": 100, "max_total_mb": 10,
                                "timeout_seconds": 10, "keep_nonmatching": True, "engine": "auto"},
                               lambda _: None, __import__("threading").Event())
            stats = proc.run()
            result = out / "branch" / "album" / "sub" / "picture.weird"
            self.assertTrue(result.is_file())
            self.assertEqual(result.read_bytes(), payload)
            self.assertEqual(stats.extracted, 2)
            self.assertEqual(stats.media_saved, 1)


if __name__ == "__main__":
    unittest.main()
