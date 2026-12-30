#!/usr/bin/env python3
"""Loopback Wyoming adapter for the locally installed Kokoro model and Piper."""
import json
import os
import re
import socket
import struct
import sys
import threading
from pathlib import Path

from kokoro_onnx import Kokoro

HOME = Path.home() / '.local/share/nova-speech/kokoro'
ADDRESS = ('127.0.0.1', int(os.environ.get('NOVA_KOKORO_PORT', '10210')))
PIPER = ('127.0.0.1', int(os.environ.get('NOVA_PIPER_PORT', '10200')))
PIPER_VOICES = {'en_US-lessac-medium', 'es_ES-davefx-medium'}
FORMAT = {'rate': 24000, 'width': 2, 'channels': 1}
MAX_TEXT = 2000
FIRST_PIECE = 45
EARLY_PIECE = 90
PIECE = 180
FUNCTION_WORDS = frozenset('a al con de del e el en la las los no o para por que se sin su un una y'.split())
INFERENCE_TIMEOUT = float(os.environ.get('NOVA_KOKORO_INFERENCE_TIMEOUT', '60'))
QUEUE_TIMEOUT = float(os.environ.get('NOVA_KOKORO_QUEUE_TIMEOUT', '180'))
READ_TIMEOUT = float(os.environ.get('NOVA_KOKORO_READ_TIMEOUT', '10'))
SEND_TIMEOUT = 120
slots = threading.BoundedSemaphore(4)
model_lock = threading.Lock()


def read_event(stream):
    line = stream.readline(8193)
    if not line.endswith(b'\n') or len(line) > 8192:
        raise ValueError('invalid header')
    header = json.loads(line)
    if not isinstance(header, dict) or not isinstance(header.get('type'), str):
        raise ValueError('invalid event')
    data = header.get('data', {})
    if not isinstance(data, dict):
        raise ValueError('invalid data')
    lengths = []
    for key in ('data_length', 'payload_length'):
        value = header.get(key, 0)
        if type(value) is not int or not 0 <= value <= 65536:
            raise ValueError('invalid length')
        lengths.append(value)
    def exact(n):
        value = stream.read(n)
        if len(value) != n:
            raise EOFError()
        return value
    if lengths[0]:
        extra = json.loads(exact(lengths[0]))
        if not isinstance(extra, dict):
            raise ValueError('invalid data')
        data.update(extra)
    return header['type'], data, exact(lengths[1])


def send_event(sock, kind, data=None, payload=b''):
    header = {'type': kind, 'data': data or {}, 'payload_length': len(payload)}
    sock.sendall(json.dumps(header, ensure_ascii=True).encode() + b'\n' + payload)


def pieces(text):
    # Keep sentence terminators and their trailing whitespace together when possible.
    sentences = re.finditer(r'.*?(?:[.!?…]+(?=\s|$)\s*|\n+|$)', text, re.DOTALL)
    pending = ''
    emitted = 0
    for match in sentences:
        sentence = match.group()
        if not sentence:
            continue
        limit = FIRST_PIECE if not emitted else EARLY_PIECE if emitted < 60 else PIECE
        if len(pending) + len(sentence) <= limit:
            pending += sentence
            continue
        if (pending and len(pending) >= 24 and pending.strip()
                and (emitted or len(text) > 60 or len(text) - len(pending) >= 12)):
            yield pending
            emitted += len(pending)
            pending = ''
        joined = len(pending)
        sentence = pending + sentence
        pending = ''
        while True:
            limit = FIRST_PIECE if not emitted else EARLY_PIECE if emitted < 60 else PIECE
            if len(sentence) <= limit:
                break
            prefix = sentence[:limit]
            minimum = 12 if not emitted else 24
            cut = max((i + 1 for i, c in enumerate(prefix)
                       if i >= minimum and c in ',;:—'
                       and not (c in ',:' and sentence[i - 1].isdigit()
                                and i + 1 < len(sentence) and sentence[i + 1].isdigit())), default=0)
            if not cut:
                cut = max((i + 1 for i, c in enumerate(prefix)
                           if c.isspace() and i >= max(minimum if not emitted else 1, joined)), default=0)
                if cut and not emitted:
                    while True:
                        word = re.search(r'(?i)\b(\w+)\s+$', sentence[:cut])
                        if not word or word.group(1).lower() not in FUNCTION_WORDS or word.start() < minimum:
                            break
                        cut = word.start()
            if not cut:
                cut = limit
                # Avoid ending on a numeric separator, even for a hard cut.
                if (sentence[cut - 1] in ',:' and sentence[cut - 2].isdigit()
                        and sentence[cut].isdigit()):
                    cut -= 1
            if not sentence[:cut].strip():
                leading = len(sentence) - len(sentence.lstrip())
                cut = max(limit, leading + 1)
            if ((not emitted and len(text) <= 60 and len(text) - cut < 12)
                    or not sentence[cut:].strip()):
                break
            yield sentence[:cut]
            emitted += cut
            sentence = sentence[cut:]
            joined = 0
        pending = sentence
    if pending:
        yield pending


def proxy(client, data):
    with socket.create_connection(PIPER, timeout=10) as upstream:
        upstream.settimeout(10)
        send_event(upstream, 'synthesize', data)
        total = 0
        with upstream.makefile('rb') as stream:
            while True:
                kind, event_data, payload = read_event(stream)
                total += len(payload)
                if total > 16 * 1024 * 1024 or kind not in ('audio-start', 'audio-chunk', 'audio-stop'):
                    raise ValueError('invalid upstream response')
                send_event(client, kind, event_data, payload)
                if kind == 'audio-stop':
                    break


def infer(model, piece):
    if not model_lock.acquire(timeout=QUEUE_TIMEOUT):
        print('kokoro: model queue timeout', file=sys.stderr, flush=True)
        raise TimeoutError('model queue timeout')
    done = threading.Event()
    guard = threading.Lock()
    finished = False
    def watchdog():
        if not done.wait(INFERENCE_TIMEOUT):
            with guard:
                if not finished:
                    print('kokoro: inference timeout; restarting', file=sys.stderr, flush=True)
                    os._exit(1)
    threading.Thread(target=watchdog, daemon=True).start()
    try:
        return model.create(piece, voice='em_alex', lang='es', speed=1.0, sentence_pause=0.2)
    except Exception:
        print('kokoro: model error', file=sys.stderr, flush=True)
        raise
    finally:
        with guard:
            finished = True
            done.set()
        model_lock.release()


def synthesize(client, model, text):
    send_event(client, 'audio-start', FORMAT)
    for piece in pieces(text):
        samples, rate = infer(model, piece)
        if rate != 24000 or len(samples) > 24000 * 60:
            raise ValueError('invalid model output')
        for start in range(0, len(samples), 8192):
            segment = samples[start:start + 8192]
            pcm = b''.join(struct.pack('<h', max(-32768, min(32767, int(float(sample) * 32767)))) for sample in segment)
            if pcm:
                send_event(client, 'audio-chunk', FORMAT, pcm)
    send_event(client, 'audio-stop')


def handle(client, model):
    try:
        with client:
            client.settimeout(READ_TIMEOUT)
            with client.makefile('rb') as stream:
                kind, data, payload = read_event(stream)
            voice = data.get('voice')
            text = data.get('text')
            if (kind != 'synthesize' or payload or not isinstance(text, str) or not text
                    or len(text) > MAX_TEXT or not isinstance(voice, dict)
                    or not isinstance(voice.get('name'), str)):
                return
            # A paced consumer may pause much longer than the request-read timeout.
            client.settimeout(SEND_TIMEOUT)
            if voice['name'] == 'em_alex':
                synthesize(client, model, text)
            elif voice['name'] in PIPER_VOICES:
                proxy(client, data)
    except Exception:
        # Never include exception text: model and protocol errors can contain input.
        print('kokoro: request failed', file=sys.stderr, flush=True)
    finally:
        slots.release()


def main():
    model = Kokoro(str(HOME / 'kokoro-v1.0.int8.onnx'), str(HOME / 'voices-v1.0.bin'))
    with socket.socket() as server:
        server.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        server.bind(ADDRESS)
        server.listen(4)
        while True:
            client, _ = server.accept()
            if not slots.acquire(blocking=False):
                client.close()
                continue
            threading.Thread(target=handle, args=(client, model), daemon=True).start()


if __name__ == '__main__':
    main()
