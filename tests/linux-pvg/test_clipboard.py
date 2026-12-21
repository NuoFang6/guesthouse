# SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
"""Run with python3 -IB tests/linux-pvg/test_clipboard.py. No Wayland session required."""
from pathlib import Path
import json
import runpy
import socket
import unittest
from unittest.mock import patch


class TextOffer(unittest.TestCase):
    def test_requests_only_text_and_ignores_expired_or_repeated_replies(self):
        helper = Path(__file__).resolve().parents[2] / "guest/drivers/linux-pvg/package/desktop/clipboard"
        serve = runpy.run_path(str(helper))["serve"]
        copied = []
        messages = [
            {"offer": {"id": 1, "kinds": ["image/png"]}},
            {"offer": {"id": 2, "kinds": ["text"]}},
            {"offer": {"id": 3, "kinds": ["text", "files"]}},
            {"reply": 2, "text": "old"},
            {"reply": 3, "text": "new"},
            {"reply": 3, "text": "again"},
            {"text": "explicit"},
        ]
        mac, guest = socket.socketpair()
        with mac, guest, patch.dict(serve.__globals__, watch=lambda: None, copy=copied.append):
            mac.sendall(b"".join(json.dumps(m).encode() + b"\n" for m in messages))
            mac.shutdown(socket.SHUT_WR)
            with self.assertRaises(serve.__globals__["Gone"]):
                serve(guest.fileno())
            guest.shutdown(socket.SHUT_WR)
            with mac.makefile("rb") as stream:
                lines = [json.loads(line) for line in stream if line.strip()]
        self.assertIn("mac-offer", lines[0]["kinds"])
        self.assertEqual(lines[1:], [{"want": {"id": i, "kind": "text"}} for i in (2, 3)])
        self.assertEqual(copied, ["new", "explicit"])


if __name__ == "__main__":
    unittest.main()
