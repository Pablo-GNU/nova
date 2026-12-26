import sys
import tempfile
import types
import unittest
import wave
from pathlib import Path
from unittest.mock import patch

import numpy  # Keep the extension loaded across patched module dictionaries.
import features


class RecordingTests(unittest.TestCase):
    def test_feature_cli_keeps_testing_recording_isolated_and_rejects_bad_audio(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            run = root / 'run/fixture'
            aug = root / 'run/aug'
            recordings = root / 'recordings'
            recordings.mkdir()
            for subdir in ('audioset', 'fma', 'rir'):
                path = aug / subdir / 'noise.wav'
                path.parent.mkdir(parents=True)
                path.write_bytes(b'noise')
            for kind in ('positive', 'near_miss'):
                for split in ('training', 'validation', 'testing'):
                    path = run / 'clips' / kind / split / 'synthetic.wav'
                    path.parent.mkdir(parents=True)
                    with wave.open(str(path), 'wb') as wav:
                        wav.setparams((1, 2, 16000, 0, 'NONE', 'not compressed'))
                        wav.writeframes(b'\x00\x01' * 16000)
            name = next(f's_oye-nova_2m_{i}.wav' for i in range(1000)
                        if features.recording_split(f's_oye-nova_2m_{i}.wav') == 'testing')
            real = recordings / name
            with wave.open(str(real), 'wb') as wav:
                wav.setparams((1, 2, 16000, 0, 'NONE', 'not compressed'))
                wav.writeframes(b'\x00\x01' * 16000)
            observed = []

            class Spectrogram:
                def __init__(self, src, *args, **kwargs):
                    observed.append(list(src.paths))

                def spectrogram_generator(self, **kwargs):
                    return iter(())

            modules = {
                'mmap_ninja.ragged': types.SimpleNamespace(
                    RaggedMmap=types.SimpleNamespace(from_generator=lambda *a, **k: None)),
                'microwakeword.audio.augmentation': types.SimpleNamespace(
                    Augmentation=lambda **kwargs: None),
                'microwakeword.audio.spectrograms': types.SimpleNamespace(
                    SpectrogramGeneration=Spectrogram),
            }
            args = ['features.py', 'clips', '--run', str(run), '--aug', str(aug),
                    '--recordings', str(recordings)]
            with (patch.dict(sys.modules, modules), patch('features.RUN', root / 'run'),
                  patch('sys.argv', args), patch('builtins.print')):
                features.main()
            self.assertNotIn(real, observed[0])
            self.assertNotIn(real, observed[1])
            self.assertIn(real, observed[2])

            bad_run = root / 'run/bad'
            bad_run.mkdir()
            with wave.open(str(real), 'wb') as wav:
                wav.setparams((2, 2, 16000, 0, 'NONE', 'not compressed'))
                wav.writeframes(b'\x00\x01' * 100)
            args[3] = str(bad_run)
            with (patch.dict(sys.modules, modules), patch('features.RUN', root / 'run'),
                  patch('sys.argv', args), self.assertRaisesRegex(ValueError, '16 kHz mono')):
                features.main()
            self.assertFalse((bad_run / 'features').exists())


if __name__ == '__main__':
    unittest.main()
