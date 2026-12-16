import importlib.util
import json
import os
import socket
import tempfile
import threading
import unittest
from pathlib import Path

MODULE_PATH = Path(__file__).resolve().parents[1] / "guest" / "clipboard.py"
SPEC = importlib.util.spec_from_file_location("gh_clipboard", MODULE_PATH)
clip = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(clip)


class ClipboardHelpersTest(unittest.TestCase):
    def test_passes_filters_empty_nul_and_oversized(self):
        self.assertTrue(clip.passes("hello"))
        self.assertTrue(clip.passes("zażółć 日本語"))
        self.assertFalse(clip.passes(""))
        self.assertFalse(clip.passes("a\0b"))
        self.assertFalse(clip.passes("x" * (clip.MOST_TEXT + 1)))

    def test_pick_text_mime_prefers_utf8(self):
        self.assertEqual(clip.pick_text_mime(["image/png", "text/plain", "text/plain;charset=utf-8"]), "text/plain;charset=utf-8")
        self.assertEqual(clip.pick_text_mime(["UTF8_STRING"]), "UTF8_STRING")
        self.assertEqual(clip.pick_text_mime((["text/plain;charset=utf-8", "UTF8_STRING"],)), "text/plain;charset=utf-8")
        self.assertIsNone(clip.pick_text_mime(["image/png"]))

    def test_parse_and_encode_round_trip(self):
        line = clip.encode_text_line("line1\nline2")
        self.assertTrue(line.endswith(b"\n"))
        self.assertEqual(clip.parse_host_line(line), "line1\nline2")
        self.assertIsNone(clip.parse_host_line(b'{"hello":1}\n'))
        self.assertIsNone(clip.parse_host_line(b'not json\n'))

    def test_port_link_round_trip_over_unix_socket(self):
        with tempfile.TemporaryDirectory() as tmp:
            sock_path = os.path.join(tmp, "clipboard.sock")
            srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
            srv.bind(sock_path)
            srv.listen(1)

            received_by_host = []

            def host_side():
                conn, _ = srv.accept()
                conn.sendall(clip.encode_text_line("from-host"))
                data = conn.recv(4096)
                received_by_host.append(data)
                conn.close()
                srv.close()

            t = threading.Thread(target=host_side)
            t.start()

            link = clip.open_link("", sock_path)
            lines = iter(link.read_lines())
            first = next(lines)
            self.assertEqual(clip.parse_host_line(first), "from-host")
            link.send_text("from-guest")
            link.close()
            t.join(timeout=3)
            self.assertEqual(clip.parse_host_line(received_by_host[0]), "from-guest")


if __name__ == "__main__":
    unittest.main()
