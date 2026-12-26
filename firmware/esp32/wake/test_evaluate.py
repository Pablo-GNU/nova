import json
import tempfile
import unittest
import wave
from pathlib import Path
from unittest.mock import patch

import numpy as np

import evaluate
from evaluate import Scores, classify_clip, long_wavs, main, mix_snr, parse_clip_name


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
            write_wav(run / 'clips/positive/testing/oye-nova_spanish_voice_1.wav')
            write_wav(run / 'clips/near_miss/testing/hola_spanish_voice_1.wav')
            write_wav(root / 'run/noise/audioset/noise.wav')
            write_wav(root / 'recordings/person_oye-nova_2m_1.wav')
            write_wav(root / 'ambient/long.wav')
            args = ['evaluate.py', '--model', str(root / 'model'), '--run', str(run),
                    '--ambient-wavs', str(root / 'ambient'), '--recordings',
                    str(root / 'recordings'), '--snr', '10,0', '--noise-dir',
                    str(root / 'run/noise')]
            with (patch('evaluate.WAKE', root), patch('sys.argv', args),
                  patch('evaluate.Stream') as stream, patch('evaluate.recording_split',
                  return_value='testing'), patch('evaluate.get_ambient',
                  return_value=([0.1] * 30, 60, 0, 'same-audio')), patch('evaluate.agreement',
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
            self.assertEqual(row['snr']['10']['oye-nova']['hits'], 1)
            self.assertEqual(row['snr']['0']['oye-nova']['hits'], 1)
            self.assertEqual(row['wav_faph'], 7200)

    def test_comparison_board_rates_legacy_and_identical_negatives(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            run = root / 'run/fixture'
            names = [('positive', 'oye-nova_spanish_voice_1.wav'),
                     ('positive', 'hola-nova_spanish_voice_2.wav'),
                     ('near_miss', 'hola-nova_spanish_voice_3.wav'),
                     ('near_miss', 'hola-nova_spanish_voice_4.wav'),
                     ('near_miss', 'hey-nova_spanish_voice_5.wav')]
            for kind, name in names:
                path = run / 'clips' / kind / 'testing' / name
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_bytes(name.encode())
            recording = root / 'recordings/person_hey-nova_2m_1.wav'
            recording.parent.mkdir()
            recording.write_bytes(b'legacy recording')
            args = ['evaluate.py', '--compare', str(root / 'a'), str(root / 'b'),
                    '--run', str(run), '--faph-limit', '0.2', '--window', '1',
                    '--recordings', str(recording.parent)]
            seen = {}

            def classify(path, model):
                seen.setdefault(model.name, []).append(path.name)
                score = 251 if path.name.endswith(('1.wav', '2.wav')) else 250
                values = Scores()
                values.extend([score / 256] * 5)
                values.board_values.extend([score] * 5)
                return values

            with (patch('evaluate.WAKE', root), patch('sys.argv', args),
                  patch('evaluate.classify_clip', side_effect=classify),
                  patch('evaluate.recording_split', return_value='testing'),
                  patch('evaluate.get_ambient', return_value=([0.1] * 5, 3600, 0, 'same-audio')),
                  patch('evaluate.agreement', return_value={}), patch('builtins.print'),
                  patch('evaluate.evaluate_model', wraps=evaluate.evaluate_model) as evaluate_call):
                main()
            self.assertEqual([call.args[0].model for call in evaluate_call.call_args_list],
                             [None, None])
            result = json.loads((run / 'evaluation.json').read_text())
            self.assertEqual(seen['a'], seen['b'])
            self.assertEqual(result['faph_limit'], 0.2)
            for model in result['models']:
                self.assertTrue(model['recommended']['qualified'])
                self.assertLessEqual(model['recommended']['faph'], 0.2)
                self.assertEqual(model['recommended']['near_miss_rates']['hola-nova']['total'], 3)
                self.assertEqual(model['recommended']['recall_by_phrase']['oye-nova']['total'], 1)
                board = model['board']
                self.assertEqual((board['cutoff'], board['window']), (250 / 255, 5))
                self.assertEqual(board['recall_by_phrase']['oye-nova']['recall'], 1)
                self.assertEqual(board['near_miss_rates']['hola-nova'],
                                 {'hits': 1, 'total': 3, 'recall': 1 / 3})
                self.assertEqual(board['near_miss_rates']['hey-nova']['recall'], 0.5)
                self.assertEqual(board['near_miss_rates']['hey-nova']['total'], 2)

    def test_ambient_uses_and_fingerprints_actual_negative_pcm(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            shard = root / 'data/mls/test-000.parquet'
            shard.parent.mkdir(parents=True)
            shard.touch()
            rows = [{'audio': {'bytes': b'a'}, 'transcript': 'ordinary speech'},
                    {'audio': {'bytes': b'b'}, 'transcript': 'oye nova'}]
            with (patch('evaluate.WAKE', root), patch('evaluate.Stream') as stream,
                  patch('evaluate.parquet_rows', side_effect=lambda *args: iter(rows)),
                  patch('evaluate.read_audio', return_value=np.array([0.25, -0.5])),
                  patch('evaluate.warm')):
                stream.return_value.push.return_value = [0.1]
                first = evaluate.get_ambient('a', 1)
                second = evaluate.get_ambient('b', 1)
            self.assertEqual(first, second)
            self.assertEqual(first[:3], ([0.1], 2 / 16000, 1))
            calls = stream.return_value.push.call_args_list
            np.testing.assert_array_equal(calls[0].args[0], calls[1].args[0])

    def test_comparison_rejects_different_ambient_with_same_duration(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            run = root / 'run/fixture'
            for kind, name in [('positive', 'oye-nova_spanish_v_1.wav'),
                               ('near_miss', 'hola_spanish_v_2.wav')]:
                path = run / 'clips' / kind / 'testing' / name
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_bytes(b'clip')
            args = ['evaluate.py', '--compare', str(root / 'a'), str(root / 'b'),
                    '--run', str(run)]
            ambient = [([0.1] * 5, 3600, 0, 'first'),
                       ([0.1] * 5, 3600, 0, 'different')]
            with (patch('evaluate.WAKE', root), patch('sys.argv', args),
                  patch('evaluate.classify_clip', return_value=[0.8] * 5),
                  patch('evaluate.get_ambient', side_effect=ambient),
                  patch('evaluate.agreement', return_value={}), patch('builtins.print'),
                  self.assertRaisesRegex(ValueError, 'same negative')):
                main()
            self.assertFalse((run / 'evaluation.json').exists())

    def test_snr_mixing(self):
        signal = np.full(100, 0.1, dtype=np.float32)
        noise = np.ones(100, dtype=np.float32)
        mixed = mix_snr(signal, noise, 20)
        self.assertAlmostEqual(float(np.sqrt(np.mean((mixed - signal) ** 2))), 0.01, places=6)
        with self.assertRaises(ValueError):
            mix_snr(signal, np.zeros(100), 0)


if __name__ == '__main__':
    unittest.main()
