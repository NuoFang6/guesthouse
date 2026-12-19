"""Run with unittest. No hardware or guest is needed."""
import json
import os
from pathlib import Path
import socket
import subprocess
import tempfile
import unittest


class Provider(unittest.TestCase):
    def test_status_lifetime(self):
        plugin = Path(__file__).resolve().parents[1] / "bin" / "usb-profile"
        with tempfile.TemporaryDirectory() as folder, socket.socket(
            socket.AF_UNIX, socket.SOCK_SEQPACKET
        ) as server:
            path = os.path.join(folder, "provider.sock")
            server.bind(path)
            server.listen(1)
            server.settimeout(5)
            env = dict(os.environ, GUESTHOUSE_PLUGIN_SOCKET=path,
                       GUESTHOUSE_PLUGIN="usb-profile-example")
            with subprocess.Popen([plugin], env=env) as program:
                try:
                    with server.accept()[0] as client:
                        client.settimeout(5)

                        def send(**obj):
                            client.send(json.dumps(obj).encode())

                        def read():
                            return json.loads(client.recv(65536))

                        hello = read()
                        self.assertEqual(hello, dict(t="hello", v=1, plugin="usb-profile-example"))
                        send(**hello, granted=["usb-provider"])
                        self.assertIn("Choose", read()["text"])
                        event = dict(t="usb-group", profile="calls", key="a" * 32)
                        members = [dict(role=role, vendor=1, product=2, interface_classes=[1, 14])
                                   for role in ("camera", "microphone")]
                        send(**event, members=members)
                        self.assertEqual(read(), dict(t="status", level="ok",
                                                     text="Selected camera + microphone"))
                        send(**event, members=[])
                        self.assertEqual(read()["text"], "Sharing stopped.")
                        send(t="revoked", capability="usb-provider")
                        self.assertEqual(program.wait(timeout=5), 0)
                finally:
                    if program.poll() is None:
                        program.terminate()


if __name__ == "__main__":
    unittest.main()
