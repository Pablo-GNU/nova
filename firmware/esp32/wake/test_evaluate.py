import json
import tempfile
import unittest
import wave
from pathlib import Path
from unittest.mock import patch

import numpy as np

from evaluate import classify_clip, long_wavs, main, mix_snr, parse_clip_name


class EvaluateTests(unittest.TestCase):
    def test_clip_name(self):
        self.assertEqual(parse_clip_name('hola-nova_spanish_es_ES-test_000001.wav'),
                         ('hola-nova', 'spanish'))
        self.assertEqual(parse_clip_name('hola-mamá_libritts_libritts-speaker1_0001.wav'),
                         ('hola-mamá', 'libritts'))
        self.assertEqual(parse_clip_name('oye-nova_romance_voice_0001.wav'),
                         ('oye-nova', 'romance'))
        with self.assertRaises(ValueError):
            parse_clip_name('bad.wav')

    def test_classify_clip_streams_silent_tail(self):
        samples = np.array([100, -200, 300], dtype=np.int16)
        with patch('evaluate.Stream') as stream, patch('evaluate.wav_pcm', return_value=samples):
            stream.return_value.push.return_value = [0.8]
            self.assertEqual(classify_clip('clip.wav', 'model'), [0.8])
        calls = stream.return_value.push.call_args_list
        self.assertEqual(len(calls), 2)
        np.testing.assert_array_equal(calls[0].args[0], np.zeros(16000, dtype=np.int16))
        np.testing.assert_array_equal(calls[1].args[0], np.concatenate(
            (samples, np.zeros(8000, dtype=np.int16))))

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
            result = json.loads((run / 'evaluation.json').read_text())
            self.assertEqual(result['tail_ms'], 500)
            calls = stream.return_value.push.call_args_list
            # Positive, negative and real clips, long WAV, then two noisy positives.
            self.assertEqual([len(call.args[0]) for call in calls],
                             [16000, 24000, 16000, 24000, 16000, 16000,
                              16000, 24000, 16000, 24000, 16000, 24000])
            for index in (9, 11):
                self.assertTrue(np.all(calls[index].args[0][-8000:] != 0))
            row = result['rows'][0]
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
