import json
import tempfile
import unittest
import wave
from pathlib import Path
from unittest.mock import patch

import numpy as np

from evaluate import long_wavs, main, mix_snr, parse_clip_name


class EvaluateTests(unittest.TestCase):
    def test_clip_name(self):
        self.assertEqual(parse_clip_name('hola-nova_spanish_es_ES-test_000001.wav'),
                         ('hola-nova', 'spanish'))
        self.assertEqual(parse_clip_name('hola-mamá_libritts_libritts-speaker1_0001.wav'),
                         ('hola-mamá', 'libritts'))
        with self.assertRaises(ValueError):
            parse_clip_name('bad.wav')

    def test_long_wavs_reset_between_files(self):
        with tempfile.TemporaryDirectory() as directory:
            for name in ('one.wav', 'two.wav'):
                with wave.open(str(Path(directory) / name), 'wb') as wav:
                    wav.setparams((1, 2, 16000, 0, 'NONE', 'not compressed'))
                    wav.writeframes(np.zeros(16000, dtype='<i2').tobytes())
            with patch('evaluate.Stream') as stream:
                stream.return_value.push.return_value = [0.1]
                streams, seconds = long_wavs(Path(directory), 'unused')
            self.assertEqual(stream.call_count, 2)
            self.assertEqual(seconds, 2.0)
            self.assertEqual(streams, [[0.1], [0.1]])

    def test_cli_optional_reports(self):
        def write_wav(path):
            path.parent.mkdir(parents=True, exist_ok=True)
            with wave.open(str(path), 'wb') as wav:
                wav.setparams((1, 2, 16000, 0, 'NONE', 'not compressed'))
                wav.writeframes(np.full(16000, 1000, dtype='<i2').tobytes())

        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            run = root / 'run/fixture'
            write_wav(run / 'clips/positive/testing/hola-nova_spanish_voice_1.wav')
            write_wav(run / 'clips/near_miss/testing/hola_spanish_voice_1.wav')
            write_wav(root / 'run/noise/audioset/noise.wav')
            write_wav(root / 'recordings/person_hola-nova_2m_1.wav')
            write_wav(root / 'ambient/long.wav')
            args = ['evaluate.py', '--model', str(root / 'model'), '--run', str(run),
                    '--ambient-wavs', str(root / 'ambient'), '--recordings',
                    str(root / 'recordings'), '--snr', '10,0', '--noise-dir',
                    str(root / 'run/noise')]
            with (patch('evaluate.WAKE', root), patch('sys.argv', args),
                  patch('evaluate.Stream') as stream, patch('evaluate.get_ambient',
                  return_value=([0.1] * 30, 60, 0)), patch('evaluate.agreement',
                  return_value={'clips': 1}), patch('builtins.print')):
                stream.return_value.push.return_value = [0.8] * 30
                main()
            row = json.loads((run / 'evaluation.json').read_text())['rows'][0]
            self.assertEqual(row['real']['distance']['2m']['hits'], 1)
            self.assertEqual(row['snr']['10']['hola-nova']['hits'], 1)
            self.assertEqual(row['snr']['0']['hola-nova']['hits'], 1)
            self.assertEqual(row['wav_faph'], 7200)

    def test_snr_mixing(self):
        signal = np.full(100, 0.1, dtype=np.float32)
        noise = np.ones(100, dtype=np.float32)
        mixed = mix_snr(signal, noise, 20)
        self.assertAlmostEqual(float(np.sqrt(np.mean((mixed - signal) ** 2))), 0.01, places=6)
        with self.assertRaises(ValueError):
            mix_snr(signal, np.zeros(100), 0)


if __name__ == '__main__':
    unittest.main()
