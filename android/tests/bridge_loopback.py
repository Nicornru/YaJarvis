"""Feed synthetic rev5 audio to a datagram receiver or a locally built Jarvis core."""
import json
import os
from pathlib import Path
import shutil
import socket
import struct
import subprocess
import tempfile
import time
import unittest
import urllib.error
import urllib.request


ROOT = Path(__file__).resolve().parents[2]


def field(tag, data):
    def varint(v):
        return bytes([v]) if v < 128 else bytes([128 | (v & 127)]) + varint(v >> 7)
    return varint(tag * 8 + 2) + varint(len(data)) + data


def send_block(peer, pcm):
    channel = field(2, b"vqe") + field(3, pcm) + bytes.fromhex("38807d4000")
    packet = field(158, field(1, channel))
    wire = struct.pack("<I", len(packet)) + packet
    peer.sendall(wire[:2])
    peer.sendall(wire[2:])


def stop(proc):
    if proc.poll() is None:
        proc.terminate()
        try:
            proc.wait(timeout=5)
        except subprocess.TimeoutExpired:
            proc.kill()
            proc.wait()


class Loopback(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory(dir="/tmp")
        self.addCleanup(tmp.cleanup)
        self.data = Path(tmp.name)
        self.sock = self.data / "mic.sock"
        exe = self.data / "bridge"
        subprocess.run([os.environ.get("CC", "cc"), "-std=c11", "-D_DARWIN_C_SOURCE",
                        "-Wall", "-Wextra", "-Werror", ROOT / "android/vqe_bridge.c",
                        "-o", exe], check=True)
        self.server = socket.socket()
        self.addCleanup(self.server.close)
        self.server.bind(("127.0.0.1", 0))
        self.server.listen(1)
        self.server.settimeout(4)
        self.command = [exe, "--sock", self.sock, "--port", str(self.server.getsockname()[1]),
                        "--fallback-port", "0", "--first-frame-timeout", "1"]

    def connect(self):
        proc = subprocess.Popen(self.command)
        self.addCleanup(stop, proc)
        peer, _ = self.server.accept()
        self.addCleanup(peer.close)
        peer.settimeout(2)
        with peer.makefile("rb") as incoming:
            self.assertEqual(incoming.read(9), bytes.fromhex("05000000fa09021a00"))
        return proc, peer

    def test_silent_peer_times_out(self):
        with socket.socket(socket.AF_UNIX, socket.SOCK_DGRAM) as receiver:
            receiver.bind(str(self.sock))
            proc, _ = self.connect()
            self.assertEqual(proc.wait(timeout=4), 3)

    def test_synthetic_stream(self):
        with socket.socket(socket.AF_UNIX, socket.SOCK_DGRAM) as receiver:
            receiver.bind(str(self.sock))
            receiver.settimeout(2)
            proc, peer = self.connect()
            sent = bytearray()
            received = bytearray()
            for i in range(5):
                pcm = bytes((x + i) % 251 for x in range(2048))
                sent.extend(pcm)
                send_block(peer, pcm)
                while len(sent) - len(received) >= 320:
                    piece = receiver.recv(4096)
                    self.assertEqual(len(piece), 320)
                    received.extend(piece)
            self.assertEqual(received, sent)
            # Once audio arrives the startup timeout must be disarmed.
            with self.assertRaises(subprocess.TimeoutExpired):
                proc.wait(timeout=1.2)
            proc.terminate()
            self.assertEqual(proc.wait(timeout=2), 0)

    @unittest.skipUnless(os.environ.get("JARVIS_TEST_CORE"), "set JARVIS_TEST_CORE for integration")
    def test_core(self):
        shutil.copy(ROOT / "models/wake.bin", self.data)
        with socket.socket() as reserve:
            reserve.bind(("127.0.0.1", 0))
            addr = "127.0.0.1:%d" % reserve.getsockname()[1]
        core = subprocess.Popen([os.environ["JARVIS_TEST_CORE"], "-data", self.data,
                                 "-listen", addr, "-mic", self.sock],
                                env={**os.environ, "JARVIS_NO_AUTOUPDATE": "1", "JARVIS_NO_COUNTER": "1"})
        self.addCleanup(stop, core)
        local = urllib.request.build_opener(urllib.request.ProxyHandler({}))

        def wait_mic(expected, timeout):
            deadline = time.monotonic() + timeout
            while time.monotonic() < deadline:
                self.assertIsNone(core.poll(), "core exited")
                if self.sock.is_socket():
                    try:
                        with local.open(f"http://{addr}/healthz", timeout=1) as response:
                            health = json.load(response)
                        if health["ready"] and health["mic"] is expected:
                            return
                    except urllib.error.URLError as exc:
                        if not isinstance(exc.reason, ConnectionRefusedError):
                            raise
                time.sleep(0.05)
            self.fail(f"core did not reach ready=true, mic={expected}")

        wait_mic(False, 15)
        _, peer = self.connect()
        send_block(peer, bytes(2048))
        wait_mic(True, 2)


if __name__ == "__main__":
    unittest.main()
