import json
import os
from pathlib import Path
import socket
import subprocess
import tempfile
import unittest

PROGRAM = Path(__file__).resolve().parents[1] / "bin" / "example"


class Example(unittest.TestCase):
    def test_subscription_status_and_stop(self):
        with tempfile.TemporaryDirectory() as tmp, socket.socket(socket.AF_UNIX, socket.SOCK_SEQPACKET) as server:
            endpoint = str(Path(tmp) / "link")
            server.bind(endpoint)
            server.listen(1)
            server.settimeout(5)
            env = dict(os.environ, GUESTHOUSE_PLUGIN_SOCKET=endpoint, GUESTHOUSE_PLUGIN="example")
            with subprocess.Popen([PROGRAM], env=env, stdout=subprocess.PIPE, text=True) as child:
                try:
                    conn, _ = server.accept()
                    with conn:
                        conn.settimeout(5)
                        hello = json.loads(conn.recv(65536))
                        self.assertEqual(hello, {"t": "hello", "v": 1, "plugin": "example"})
                        conn.send(json.dumps(dict(hello, granted=["events"])).encode())
                        request = json.loads(conn.recv(65536))
                        self.assertEqual(request["t"], "subscribe")
                        conn.send(b'{"t":"answer","id":1,"ok":true}')
                        conn.send(b'{"t":"event","kind":"stopping"}')
                        self.assertEqual(json.loads(conn.recv(65536))["text"], "stopping")
                        conn.send(b'{"t":"event","kind":"stopped"}')
                        output, _ = child.communicate(timeout=5)
                        self.assertEqual(child.returncode, 0)
                        self.assertEqual(output.splitlines(), ["stopping", "stopped"])
                finally:
                    if child.poll() is None:
                        child.kill()


if __name__ == "__main__":
    unittest.main()
