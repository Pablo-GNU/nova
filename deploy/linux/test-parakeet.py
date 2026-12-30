import json
import os
import socket
import subprocess
import sys
import tempfile
import threading
import time
import unittest
from pathlib import Path

SCRIPT = Path(__file__).with_name('nova-parakeet.py')
FORMAT = {'rate': 16000, 'width': 2, 'channels': 1}


def event(sock, kind, data=None, payload=b'', extra=None):
    extra = json.dumps(extra).encode() if extra is not None else b''
    header = {'type': kind, 'data': data or {}, 'data_length': len(extra), 'payload_length': len(payload)}
    sock.sendall(json.dumps(header).encode() + b'\n' + extra + payload)


def free_port():
    with socket.socket() as sock:
        sock.bind(('127.0.0.1', 0))
        return sock.getsockname()[1]


class SidecarTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        root = Path(self.tmp.name)
        model = root / '.local/share/nova-speech/parakeet/model'
        model.mkdir(parents=True)
        for name in ('config.json', 'encoder-model.int8.onnx', 'decoder_joint-model.int8.onnx', 'vocab.txt'):
            (model / name).touch()
        (root / 'numpy.py').write_text('''
import array
float32 = float
def zeros(n, dtype): return [0.0] * n
class Samples(list):
 def astype(self, dtype): return self
 def __truediv__(self, value): return Samples(x / value for x in self)
def frombuffer(data, dtype):
 a = array.array('h'); a.frombytes(data)
 return Samples(a)
''')
        (root / 'onnx_asr.py').write_text('''
import os, time, threading
assert os.environ.get('HF_HUB_OFFLINE') == '1'
lock = threading.Lock()
def load_model(name, path, *, quantization):
 assert name == 'nemo-parakeet-tdt-0.6b-v3' and path.endswith('/parakeet/model') and quantization == 'int8'
 return Model()
class Model:
 def recognize(self, samples, sample_rate):
  assert sample_rate == 16000
  if len(samples) == 16000 and not any(samples): return ''
  if samples and samples[0] == -1: time.sleep(10)
  if samples and samples[0] == -0.5: raise ValueError('PRIVATE AUDIO')
  assert lock.acquire(blocking=False), 'overlapping inference'
  try:
   time.sleep(0.03)
   return 'sí, ' + ','.join(str(round(x * 32768)) for x in samples[:3])
  finally: lock.release()
''')
        self.port = free_port()
        self.env = dict(os.environ, HOME=self.tmp.name, PYTHONPATH=self.tmp.name,
                        NOVA_PARAKEET_PORT=str(self.port), NOVA_PARAKEET_INFERENCE_TIMEOUT='0.4',
                        NOVA_PARAKEET_READ_TIMEOUT='0.3', NOVA_PARAKEET_QUEUE_TIMEOUT='2',
                        PYTHONDONTWRITEBYTECODE='1')
        self.proc = subprocess.Popen([sys.executable, str(SCRIPT)], env=self.env, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
        for _ in range(100):
            if self.proc.poll() is not None:
                self.fail('sidecar exited: ' + self.proc.stderr.read().decode())
            try:
                with socket.create_connection(('127.0.0.1', self.port), .1): return
            except OSError: time.sleep(.02)
        self.fail('sidecar did not start')

    def tearDown(self):
        if self.proc.poll() is None: self.proc.terminate()
        self.proc.wait(timeout=5)
        self.proc.stderr.close()
        self.tmp.cleanup()

    def connect(self):
        sock = socket.create_connection(('127.0.0.1', self.port), 2)
        sock.settimeout(3)
        return sock

    def start(self, sock):
        event(sock, 'transcribe', extra={'language': 'es'})
        event(sock, 'audio-start', FORMAT)

    def result(self, sock):
        with sock.makefile('rb') as stream:
            line = stream.readline()
            if not line: return None
            header = json.loads(line)
            self.assertEqual(header['type'], 'transcript')
            return header['data']['text']

    def test_contract_chunk_reassembly_and_unicode(self):
        with self.connect() as sock:
            self.start(sock)
            event(sock, 'audio-chunk', FORMAT, b'\x01\x00\x02\x00')
            event(sock, 'audio-chunk', FORMAT, b'\x03\x00')
            event(sock, 'audio-stop')
            self.assertEqual(self.result(sock), 'sí, 1,2,3')

    def test_empty_audio(self):
        with self.connect() as sock:
            self.start(sock); event(sock, 'audio-stop')
            self.assertEqual(self.result(sock), '')

    def test_invalid_and_limits(self):
        cases = [lambda s: event(s, 'audio-start', FORMAT),
                 lambda s: (self.start(s), event(s, 'audio-chunk', FORMAT, b'x')),
                 lambda s: (self.start(s), event(s, 'audio-chunk', dict(FORMAT, rate=8000), b'xx')),
                 lambda s: (event(s, 'transcribe'), event(s, 'audio-start', dict(FORMAT, width=1))),
                 lambda s: s.sendall(b'{bad}\n'),
                 lambda s: (self.start(s), [event(s, 'audio-chunk', FORMAT, b'xx' * 16000) for _ in range(31)])]
        for send in cases:
            with self.subTest(send=send), self.connect() as sock:
                try:
                    send(sock)
                    self.assertIsNone(self.result(sock))
                except (BrokenPipeError, ConnectionResetError): pass
        with self.connect() as sock:
            self.start(sock)
            for _ in range(30): event(sock, 'audio-chunk', FORMAT, b'\x01\x00' * 16000)
            event(sock, 'audio-stop')
            self.assertEqual(self.result(sock), 'sí, 1,1,1')

    def test_health_and_concurrent_clients(self):
        with self.connect(): pass
        results = []
        def request():
            with self.connect() as sock:
                self.start(sock); event(sock, 'audio-chunk', FORMAT, b'\x01\x00'); event(sock, 'audio-stop')
                results.append(self.result(sock))
        threads = [threading.Thread(target=request) for _ in range(3)]
        for thread in threads: thread.start()
        for thread in threads: thread.join()
        self.assertEqual(results, ['sí, 1'] * 3)

    def test_health_is_silent_and_read_timeout(self):
        with self.connect(): pass
        with self.connect() as sock:
            self.assertIsNone(self.result(sock))
        self.proc.terminate()
        self.proc.wait(timeout=3)
        log = self.proc.stderr.read().decode()
        self.assertEqual(log.count('request failed'), 1)

    def test_missing_model_file_fails_statically(self):
        (Path(self.tmp.name) / '.local/share/nova-speech/parakeet/model/vocab.txt').unlink()
        proc = subprocess.run([sys.executable, str(SCRIPT)], env=self.env, capture_output=True, timeout=3)
        self.assertNotEqual(proc.returncode, 0)
        self.assertEqual(proc.stderr.decode(), 'parakeet: model files missing\n')

    def test_model_error_and_watchdog_are_private(self):
        with self.connect() as sock:
            self.start(sock); event(sock, 'audio-chunk', FORMAT, b'\x00\xc0'); event(sock, 'audio-stop')
            self.assertIsNone(self.result(sock))
        with self.connect() as sock:
            self.start(sock); event(sock, 'audio-chunk', FORMAT, b'\x00\x80'); event(sock, 'audio-stop')
            self.assertIsNone(self.result(sock))
        self.assertNotEqual(self.proc.wait(timeout=3), 0)
        log = self.proc.stderr.read().decode()
        self.assertNotIn('PRIVATE', log)
        self.assertIn('inference timeout', log)


if __name__ == '__main__': unittest.main()
