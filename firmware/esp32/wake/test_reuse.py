import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

from evaluate import parse_clip_name


class ReuseTests(unittest.TestCase):
    def test_links_splits_and_refuses_existing_destination(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            source, dest = root / 'source', root / 'dest'
            for kind, split, name in [('positive', 'training', 'oye-nova_spanish_v_1.wav'),
                                      ('positive', 'testing', 'hola-nova_spanish_v2_2.wav'),
                                      ('near_miss', 'validation', 'hola_spanish_v3_3.wav')]:
                path = source / 'clips' / kind / split / name
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_bytes(b'clip')
            command = [sys.executable, str(Path(__file__).with_name('reuse.py')),
                       '--from', str(source), '--to', str(dest)]
            result = subprocess.run(command, capture_output=True, text=True)
            self.assertEqual(result.returncode, 0, result.stderr)
            target = dest / 'clips/near_miss/testing/hola-nova_spanish_v2_2.wav'
            self.assertEqual(target.stat().st_ino,
                             (source / 'clips/positive/testing' / target.name).stat().st_ino)
            self.assertIn('hola-nova', result.stdout)
            again = subprocess.run(command, capture_output=True, text=True)
            self.assertNotEqual(again.returncode, 0)

    def test_multiple_sources_collision_and_split_conflict(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            sources = [root / 'first', root / 'second']
            name = 'oye-nova_spanish_es_ES-carlfm-medium-speaker0_000001.wav'
            for i, source in enumerate(sources):
                path = source / 'clips/positive/training' / name
                path.parent.mkdir(parents=True)
                path.write_bytes(bytes([i]))
            command = [sys.executable, str(Path(__file__).with_name('reuse.py')),
                       '--from', *(str(s) for s in sources), '--to', str(root / 'out')]
            result = subprocess.run(command, capture_output=True, text=True)
            self.assertEqual(result.returncode, 0, result.stderr)
            outputs = sorted((root / 'out/clips/positive/training').glob('*.wav'))
            self.assertEqual(len(outputs), 2)
            self.assertEqual({p.read_bytes() for p in outputs}, {b'\x00', b'\x01'})
            self.assertTrue(all(parse_clip_name(p.name) == ('oye-nova', 'spanish')
                                for p in outputs))
            self.assertIn('positive oye-nova training: 2', result.stdout)
            before = [(p.name, p.stat().st_ino) for p in outputs]
            again = subprocess.run(command, capture_output=True, text=True)
            self.assertNotEqual(again.returncode, 0)
            self.assertEqual(before, [(p.name, p.stat().st_ino) for p in outputs])

            conflict = sources[1] / 'clips/near_miss/testing' / name.replace(
                'oye-nova', 'hola-nova')
            conflict.parent.mkdir(parents=True)
            conflict.write_bytes(b'conflict')
            command[-1] = str(root / 'conflict')
            result = subprocess.run(command, capture_output=True, text=True)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn('split', result.stderr.lower())
            self.assertFalse((root / 'conflict').exists())

    def test_quality_and_libritts_speaker_conflicts_refused(self):
        cases = [('spanish_es_MX-ald-medium-speaker0',
                  'spanish_es_MX-ald-x_low-speaker1'),
                 ('libritts_libritts-speaker17', 'libritts_libritts-speaker17')]
        for first, second in cases:
            with self.subTest(first=first), tempfile.TemporaryDirectory() as temp:
                root = Path(temp)
                for source, split, identity in [('a', 'training', first),
                                                ('b', 'testing', second)]:
                    path = (root / source / 'clips/positive' / split /
                            f'oye-nova_{identity}_000001.wav')
                    path.parent.mkdir(parents=True)
                    path.write_bytes(b'clip')
                dest = root / 'out'
                command = [sys.executable, str(Path(__file__).with_name('reuse.py')),
                           '--from', str(root / 'a'), str(root / 'b'), '--to', str(dest)]
                result = subprocess.run(command, capture_output=True, text=True)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn('conflicting splits', result.stderr)
                self.assertFalse(dest.exists())


if __name__ == '__main__':
    unittest.main()
