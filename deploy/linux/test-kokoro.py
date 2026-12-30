import json
import os
import random
import socket
import subprocess
import sys
import tempfile
import threading
import time
import unittest
from pathlib import Path

SCRIPT = Path(__file__).with_name('nova-kokoro.py')


def event(sock, kind, data=None, payload=b''):
    sock.sendall(json.dumps({'type': kind, 'data': data or {}, 'payload_length': len(payload)}).encode() + b'\n' + payload)


def read_event(f):
    header = json.loads(f.readline())
    data = header.get('data', {})
    if header.get('data_length', 0):
        data.update(json.loads(f.read(header['data_length'])))
    return header['type'], data, f.read(header.get('payload_length', 0))


def free_port():
    with socket.socket() as sock:
        sock.bind(('127.0.0.1', 0))
        return sock.getsockname()[1]


class SidecarTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        Path(self.tmp.name, 'kokoro_onnx.py').write_text('''
import time
class Kokoro:
 def __init__(self, *args): pass
 def create(self, text, voice, lang, speed, sentence_pause):
  assert (voice, lang, speed, sentence_pause) == ("em_alex", "es", 1.0, 0.2)
  if text == "STUCK PRIVATE": time.sleep(10)
  if text == "ERROR PRIVATE": raise ValueError(text)
  if text == "BULK": return [0.1] * 1400000, 24000
  return [ord(c) / 32767 for c in text], 24000
''')
        self.port, self.piper_port = free_port(), free_port()
        self.env = dict(os.environ, PYTHONPATH=self.tmp.name,
                        NOVA_KOKORO_PORT=str(self.port), NOVA_PIPER_PORT=str(self.piper_port),
                        NOVA_KOKORO_INFERENCE_TIMEOUT='0.5', NOVA_KOKORO_QUEUE_TIMEOUT='2',
                        NOVA_KOKORO_READ_TIMEOUT='0.1')
        self.start_sidecar()

    def start_sidecar(self):
        self.proc = subprocess.Popen([sys.executable, str(SCRIPT)], env=self.env,
                                     stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
        for _ in range(100):
            if self.proc.poll() is not None:
                raise RuntimeError(self.proc.stderr.read().decode())
            try:
                with socket.create_connection(('127.0.0.1', self.port), .1):
                    return
            except OSError:
                time.sleep(.02)
        self.fail('sidecar did not start')

    def tearDown(self):
        if self.proc.poll() is None:
            self.proc.terminate()
        self.proc.wait(timeout=5)
        self.proc.stderr.close()
        self.tmp.cleanup()

    def request(self, text, voice='em_alex'):
        sock = socket.create_connection(('127.0.0.1', self.port), 2)
        sock.settimeout(4)
        event(sock, 'synthesize', {'text': text, 'voice': {'name': voice}})
        return sock, sock.makefile('rb')

    def rendered_pieces(self, text):
        sock, f = self.request(text)
        with sock, f:
            self.assertEqual(read_event(f)[0], 'audio-start')
            parts = []
            while True:
                kind, _, payload = read_event(f)
                if kind == 'audio-stop':
                    return parts
                self.assertEqual(kind, 'audio-chunk')
                parts.append(''.join(chr(int.from_bytes(payload[i:i + 2], 'little', signed=True))
                                     for i in range(0, len(payload), 2)))

    def test_short_sentence_joins_next_and_accumulated_limit(self):
        sentence = ('Te cuento lo que he encontrado en el servidor, que lleva varios días encendido, '
                    'tiene bastante memoria libre y no muestra errores graves en los registros.')
        for opener in ('Perfecto. ', 'Sí. '):
            with self.subTest(opener=opener):
                text = opener + sentence
                parts = self.rendered_pieces(text)
                self.assertEqual(''.join(parts), text)
                self.assertTrue(12 <= len(parts[0]) <= 45)
                self.assertNotEqual(parts[0], opener)
        opener = 'x' * 33 + '. '
        parts = self.rendered_pieces(opener + 'y' * 400)
        self.assertEqual(parts, [opener, 'y' * 90, 'y' * 180, 'y' * 130])
        text = 'x' * 180 + '. Sí. ' + 'y' * 250
        parts = self.rendered_pieces(text)
        self.assertEqual(''.join(parts), text)
        self.assertNotIn('Sí. ', parts)

    def test_first_piece_latency_rules(self):
        for expected in [
            ['Ahora está nublado y a seis coma seis grados;', ' hoy se espera niebla y una máxima de nueve, con poca probabilidad de lluvia.'],
            ['Mañana tampoco se espera lluvia:', ' la probabilidad es del tres por ciento, con cielo parcialmente nublado.'],
        ]:
            self.assertEqual(self.rendered_pieces(''.join(expected)), expected)
        cases = [
            ('abcdefghijkl, ' + 'x' * 60, 'abcdefghijkl,'),
            ('abcdefghijkl palabra ' + 'x' * 60, 'abcdefghijkl palabra '),
            ('abcdefghijkl palabra de ' + 'x' * 60, 'abcdefghijkl palabra '),
            ('x' * 50, 'x' * 50),
            ('x' * 61, 'x' * 45),
            ('x' * 43 + '12,7' + 'x' * 30, 'x' * 43 + '12'),
        ]
        for text, first in cases:
            with self.subTest(text=text):
                parts = self.rendered_pieces(text)
                self.assertEqual(parts[0], first)
                self.assertEqual(''.join(parts), text)
                self.assertTrue(all(part.strip() for part in parts))

    def test_seeded_piece_invariants(self):
        rng = random.Random(731)
        for _ in range(50):
            text = ''.join(rng.choice('abcd 123,:;—.!?\n') for _ in range(rng.randrange(1, 700)))
            with self.subTest(text=text):
                parts = self.rendered_pieces(text)
                self.assertEqual(''.join(parts), text)
                self.assertTrue(all(part.strip() for part in parts))
                if len(text) <= 45:
                    self.assertEqual(parts, [text])
                emitted = 0
                for part in parts:
                    limit = (60 if len(parts) == 1 and len(text) <= 60 else 45) if not emitted else (90 if emitted < 60 else 180)
                    self.assertLessEqual(len(part), limit)
                    emitted += len(part)

    def test_leading_blanks_before_long_token_do_not_stop_splitting(self):
        text = 'x' * 45 + '  ' + 'y' * 1500
        parts = self.rendered_pieces(text)
        self.assertEqual(''.join(parts), text)
        self.assertTrue(all(part.strip() for part in parts))
        emitted = 0
        for part in parts:
            limit = 45 if not emitted else (90 if emitted < 60 else 180)
            self.assertLessEqual(len(part), limit)
            emitted += len(part)

    def test_long_text_streams_without_truncating_long_token(self):
        text = 'Hola mundo. ' + 'x' * 700 + ' final.'
        sock, f = self.request(text)
        with sock, f:
            kind, data, _ = read_event(f)
            self.assertEqual((kind, data), ('audio-start', {'rate': 24000, 'width': 2, 'channels': 1}))
            chunks = []
            while True:
                kind, _, payload = read_event(f)
                if kind == 'audio-stop': break
                self.assertEqual(kind, 'audio-chunk')
                chunks.append(payload)
            self.assertGreater(len(chunks), 1)
            self.assertEqual(b''.join(chunks), b''.join(ord(c).to_bytes(2, 'little', signed=True) for c in text))

    def test_first_piece_limits_and_split_boundaries(self):
        sample = ('Te cuento lo que he encontrado en el servidor, que lleva varios días encendido, '
                  'tiene bastante memoria libre, no muestra errores graves en los registros, y además todo funciona.')
        cases = [
            (sample, 'Te cuento lo que he encontrado '),
            ('palabra ' * 30 + 'fin', 'palabra ' * 5),
            ('x' * 90, 'x' * 45),
            ('x' * 91, 'x' * 45),
            ('corto,' + 'x' * 100, 'corto,' + 'x' * 39),
            ('x' * 88 + '12,7' + 'y' * 100, 'x' * 45),
            ('x' * 87 + '10:30' + 'y' * 100, 'x' * 45),
            ('x' * 90 + 'a' * 178 + '12,7' + 'z' * 100, 'x' * 45),
        ]
        for text, first in cases:
            with self.subTest(text=text):
                sock, f = self.request(text)
                with sock, f:
                    self.assertEqual(read_event(f)[0], 'audio-start')
                    parts = []
                    while True:
                        kind, _, payload = read_event(f)
                        if kind == 'audio-stop':
                            break
                        self.assertEqual(kind, 'audio-chunk')
                        parts.append(''.join(chr(int.from_bytes(payload[i:i + 2], 'little', signed=True))
                                             for i in range(0, len(payload), 2)))
                self.assertEqual(parts[0], first)
                self.assertLessEqual(len(parts[0]), 45)
                self.assertTrue(all(len(part) <= 180 for part in parts[1:]))
                self.assertEqual(''.join(parts), text)
                self.assertTrue(all(not (part.endswith((',', ':')) and part[-2:-1].isdigit()
                                         and next_part[:1].isdigit())
                                    for part, next_part in zip(parts, parts[1:])))

    def test_sentence_grouping_and_fallbacks(self):
        cases = [
            ('palabra ' * 18 + 'final.', ['palabra ' * 5, 'palabra ' * 11, 'palabra ' * 2 + 'final.']),
            ('Hola. ' + 'palabra ' * 14 + 'fin.', ['Hola. ' + 'palabra ' * 4, 'palabra ' * 10 + 'fin.']),
            ('a' * 100 + ', ' + 'b' * 100 + '.', ['a' * 45, 'a' * 55 + ',', ' ' + 'b' * 100 + '.']),
            ('a' * 100 + ' ' + 'b' * 100 + '.', ['a' * 45, 'a' * 55 + ' ', 'b' * 100 + '.']),
            ('ñ' * 400 + '.', ['ñ' * 45, 'ñ' * 90, 'ñ' * 180, 'ñ' * 85 + '.']),
            ('Una frase completa. ' * 20, ['Una frase completa. ' * 2,
                                          'Una frase completa. ' * 4,
                                          'Una frase completa. ' * 9,
                                          'Una frase completa. ' * 5]),
        ]
        for text, expected in cases:
            with self.subTest(length=len(text)):
                sock, f = self.request(text)
                with sock, f:
                    self.assertEqual(read_event(f)[0], 'audio-start')
                    chunks = []
                    while True:
                        kind, _, payload = read_event(f)
                        if kind == 'audio-stop':
                            break
                        self.assertEqual(kind, 'audio-chunk')
                        chunks.append(payload)
                    self.assertEqual(chunks, [b''.join(ord(c).to_bytes(2, 'little', signed=True)
                                                       for c in part) for part in expected])
                    self.assertEqual(b''.join(chunks), b''.join(ord(c).to_bytes(2, 'little', signed=True)
                                                                for c in text))

    def test_stuck_inference_exits_and_restart_serves_next_request(self):
        sock, f = self.request('STUCK PRIVATE')
        with sock, f:
            self.assertEqual(read_event(f)[0], 'audio-start')
            self.assertEqual(f.readline(), b'')
        self.assertNotEqual(self.proc.wait(timeout=3), 0)
        diagnostic = self.proc.stderr.read().decode()
        self.assertIn('inference timeout', diagnostic)
        self.assertNotIn('PRIVATE', diagnostic)
        self.proc.stderr.close()
        self.start_sidecar()  # systemd's restart is simulated, not installed or invoked
        sock, f = self.request('sí')
        with sock, f:
            self.assertEqual([read_event(f)[0] for _ in range(3)], ['audio-start', 'audio-chunk', 'audio-stop'])

    def test_model_error_is_diagnostic_without_content(self):
        sock, f = self.request('ERROR PRIVATE')
        with sock, f:
            self.assertEqual(read_event(f)[0], 'audio-start')
            self.assertEqual(f.readline(), b'')
        self.proc.terminate()
        self.proc.wait(timeout=3)
        diagnostic = self.proc.stderr.read().decode()
        self.assertIn('model error', diagnostic)
        self.assertNotIn('PRIVATE', diagnostic)

    def test_paced_reader_does_not_inherit_request_timeout(self):
        sock = socket.socket()
        sock.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, 4096)
        sock.settimeout(8)
        sock.connect(('127.0.0.1', self.port))
        event(sock, 'synthesize', {'text': 'BULK', 'voice': {'name': 'em_alex'}})
        with sock, sock.makefile('rb') as f:
            self.assertEqual(read_event(f)[0], 'audio-start')
            time.sleep(.6)
            total = 0
            while True:
                kind, _, payload = read_event(f)
                if kind == 'audio-stop': break
                self.assertEqual(kind, 'audio-chunk')
                total += len(payload)
            self.assertEqual(total, 2800000)

    def test_piper_known_voice_is_proxied(self):
        listener = socket.socket()
        listener.bind(('127.0.0.1', self.piper_port))
        listener.listen()
        seen = []
        def piper():
            conn, _ = listener.accept()
            with conn, conn.makefile('rb') as f:
                seen.append(read_event(f))
                event(conn, 'audio-start', {'rate': 22050, 'width': 2, 'channels': 1})
                event(conn, 'audio-chunk', {'rate': 22050, 'width': 2, 'channels': 1}, b'\x01\x02')
                event(conn, 'audio-stop')
        thread = threading.Thread(target=piper, daemon=True)
        thread.start()
        try:
            sock, f = self.request('hello', 'en_US-lessac-medium')
            with sock, f:
                self.assertEqual(read_event(f)[1]['rate'], 22050)
                self.assertEqual(read_event(f)[2], b'\x01\x02')
                self.assertEqual(read_event(f)[0], 'audio-stop')
            thread.join(3)
            self.assertFalse(thread.is_alive())
            self.assertEqual(seen[0][1]['voice']['name'], 'en_US-lessac-medium')
            self.assertEqual(seen[0][1]['text'], 'hello')
        finally:
            listener.close()

    def test_unknown_voice_and_oversized_input_rejected(self):
        for text, voice in [('hola', 'untrusted'), ('x' * 2001, 'em_alex')]:
            sock, f = self.request(text, voice)
            with sock, f:
                self.assertEqual(f.readline(), b'')

    def test_disconnect_does_not_break_next_request(self):
        sock, f = self.request('hola ' * 300)
        f.close()
        sock.close()
        sock, f = self.request('sí')
        with sock, f:
            self.assertEqual([read_event(f)[0] for _ in range(3)], ['audio-start', 'audio-chunk', 'audio-stop'])


if __name__ == '__main__':
    unittest.main()
