#!/usr/bin/env python3
"""Loopback Wyoming STT adapter for a locally provisioned Parakeet model."""
import json
import math
import os
import socket
import sys
import threading
import time
from pathlib import Path

os.environ['HF_HUB_OFFLINE'] = '1'
try:
    import numpy as np
    import onnx_asr
except Exception:
    print('parakeet: dependency import failed', file=sys.stderr, flush=True)
    sys.exit(1)

MODEL_DIR = Path.home() / '.local/share/nova-speech/parakeet/model'
FILES = ('config.json', 'encoder-model.int8.onnx', 'decoder_joint-model.int8.onnx', 'vocab.txt')
try:
    port = int(os.environ.get('NOVA_PARAKEET_PORT', '10310'))
    if not 1 <= port <= 65535:
        raise ValueError()
    ADDRESS = ('127.0.0.1', port)
    READ_TIMEOUT = float(os.environ.get('NOVA_PARAKEET_READ_TIMEOUT', '10'))
    INFERENCE_TIMEOUT = float(os.environ.get('NOVA_PARAKEET_INFERENCE_TIMEOUT', '60'))
    QUEUE_TIMEOUT = float(os.environ.get('NOVA_PARAKEET_QUEUE_TIMEOUT', '180'))
    REQUEST_TIMEOUT = float(os.environ.get('NOVA_PARAKEET_REQUEST_TIMEOUT', '60'))
    if not all(math.isfinite(value) and value > 0 for value in
               (READ_TIMEOUT, INFERENCE_TIMEOUT, QUEUE_TIMEOUT, REQUEST_TIMEOUT)):
        raise ValueError()
except (ValueError, OverflowError):
    print('parakeet: invalid configuration', file=sys.stderr, flush=True)
    sys.exit(1)
FORMAT = {'rate': 16000, 'width': 2, 'channels': 1}
MAX_AUDIO = 16000 * 2 * 30
slots = threading.BoundedSemaphore(4)
model_lock = threading.Lock()


class DeadlineReader:
    def __init__(self, client, deadline):
        self.client = client
        self.deadline = deadline
        self.buffer = bytearray()

    def check_deadline(self):
        remaining = self.deadline - time.monotonic()
        if remaining <= 0:
            raise TimeoutError()
        return remaining

    def receive(self):
        self.client.settimeout(min(READ_TIMEOUT, self.check_deadline()))
        data = self.client.recv(8192)
        self.check_deadline()
        self.buffer.extend(data)
        return bool(data)

    def readline(self, limit):
        while True:
            self.check_deadline()
            end = self.buffer.find(b'\n', 0, limit)
            if end >= 0:
                end += 1
                break
            if len(self.buffer) >= limit:
                end = limit
                break
            if not self.receive():
                end = len(self.buffer)
                break
        result = bytes(self.buffer[:end])
        del self.buffer[:end]
        return result

    def read(self, length):
        while len(self.buffer) < length:
            self.check_deadline()
            if not self.receive():
                break
        self.check_deadline()
        result = bytes(self.buffer[:length])
        del self.buffer[:length]
        return result


def read_event(stream, first=False):
    line = stream.readline(8193)
    if first and not line:
        return None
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


def infer(model, samples):
    if not model_lock.acquire(timeout=QUEUE_TIMEOUT):
        print('parakeet: model queue timeout', file=sys.stderr, flush=True)
        raise TimeoutError()
    done = threading.Event()
    guard = threading.Lock()
    finished = False
    def watchdog():
        if not done.wait(INFERENCE_TIMEOUT):
            with guard:
                if not finished:
                    print('parakeet: inference timeout; restarting', file=sys.stderr, flush=True)
                    os._exit(1)
    threading.Thread(target=watchdog, daemon=True).start()
    try:
        text = model.recognize(samples, sample_rate=16000)
        if not isinstance(text, str):
            raise ValueError('invalid model output')
        return text
    finally:
        with guard:
            finished = True
            done.set()
        model_lock.release()


def valid_format(data):
    return all(type(data.get(key)) is int and data[key] == value for key, value in FORMAT.items())


def handle(client, model, deadline):
    try:
        with client:
            stream = DeadlineReader(client, deadline)
            first = read_event(stream, first=True)
            if first is None:
                return
            kind, data, payload = first
            if kind != 'transcribe' or payload or ('language' in data and not isinstance(data['language'], str)):
                raise ValueError('invalid request')
            kind, data, payload = read_event(stream)
            if kind != 'audio-start' or payload or not valid_format(data):
                raise ValueError('invalid format')
            audio = bytearray()
            while True:
                kind, data, payload = read_event(stream)
                if kind == 'audio-stop':
                    if payload:
                        raise ValueError('invalid stop')
                    break
                if kind != 'audio-chunk' or not valid_format(data) or not payload or len(payload) % 2:
                    raise ValueError('invalid chunk')
                audio.extend(payload)
                if len(audio) > MAX_AUDIO:
                    raise ValueError('audio too long')
            client.settimeout(READ_TIMEOUT)
            text = infer(model, np.frombuffer(audio, dtype='<i2').astype(np.float32) / 32768.0) if audio else ''
            header = {'type': 'transcript', 'data': {'text': text}, 'payload_length': 0}
            client.sendall(json.dumps(header, ensure_ascii=False).encode('utf-8') + b'\n')
    except Exception:
        print('parakeet: request failed', file=sys.stderr, flush=True)
    finally:
        slots.release()


def main():
    if not all((MODEL_DIR / name).is_file() for name in FILES):
        print('parakeet: model files missing', file=sys.stderr, flush=True)
        return 1
    try:
        model = onnx_asr.load_model('nemo-parakeet-tdt-0.6b-v3', str(MODEL_DIR), quantization='int8')
        infer(model, np.zeros(16000, dtype=np.float32))
    except Exception:
        print('parakeet: model startup failed', file=sys.stderr, flush=True)
        return 1
    with socket.socket() as server:
        server.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        server.bind(ADDRESS)
        server.listen(4)
        while True:
            client, _ = server.accept()
            deadline = time.monotonic() + REQUEST_TIMEOUT
            if not slots.acquire(blocking=False):
                client.close()
                continue
            threading.Thread(target=handle, args=(client, model, deadline), daemon=True).start()


if __name__ == '__main__':
    try:
        sys.exit(main())
    except Exception:
        print('parakeet: service failed', file=sys.stderr, flush=True)
        sys.exit(1)
