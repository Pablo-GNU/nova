import tempfile
import unittest
import wave
from pathlib import Path

from generate import (LIBRITTS_POSITIVE, ROMANCE_VOICES, audio_error, clip_seed,
                      generator_speaker, generator_split, restricted_getattr, scan_existing,
                      source_counts, spanish_split, spanish_text, spanish_voice,
                      validate_phonemes, variant_for_attempt, write_clip_atomic)


class GenerationTests(unittest.TestCase):
    def test_resume_finds_valid_and_damaged_clips_without_consuming_partial(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            path = (root / 'positive/training' /
                    'hola-nova_spanish_es_AR-daniela-high-speaker0_000000.wav')
            path.parent.mkdir(parents=True)
            path.write_bytes(b'')
            (path.parent / 'unfinished.partial').write_bytes(b'partial')
            found = scan_existing(root, 'positive', 'spanish', [('hola-nova', 'hola nova')], 1)
            self.assertFalse(found[0][1])
            write_clip_atomic(path, bytes((0, 16)) * 6400)
            found = scan_existing(root, 'positive', 'spanish', [('hola-nova', 'hola nova')], 1)
            self.assertTrue(found[0][1])
            with wave.open(str(path), 'rb') as wav:
                self.assertEqual((wav.getframerate(), wav.getnchannels(), wav.getsampwidth()),
                                 (16000, 1, 2))
                self.assertEqual(wav.getnframes(), 6400)
            self.assertTrue((path.parent / 'unfinished.partial').exists())

    def test_rejected_pronunciation_uses_next_variant(self):
        self.assertEqual(variant_for_attempt(('first', 'second'), 5, 0), 'second')
        self.assertEqual(variant_for_attempt(('first', 'second'), 5, 1), 'first')

    def test_per_clip_seed_is_stable_and_distinct(self):
        self.assertEqual(clip_seed(42, 'positive', 'spanish', 1, 0),
                         clip_seed(42, 'positive', 'spanish', 1, 0))
        self.assertNotEqual(clip_seed(42, 'positive', 'spanish', 1, 0),
                            clip_seed(42, 'positive', 'spanish', 1, 1))

    def test_source_proportions_and_positive_variants(self):
        self.assertEqual(source_counts(360), {'spanish': 126, 'romance': 108, 'libritts': 126})
        self.assertEqual(source_counts(150), {'spanish': 53, 'romance': 45, 'libritts': 52})
        self.assertEqual(LIBRITTS_POSITIVE['hey-nova'], ('hˈeɪ nˈoʊvə', 'ˈeɪ nˈoʊvə'))

    def test_spanish_spelling_and_commas(self):
        self.assertEqual([spanish_text('hey-nova', i) for i in range(4)],
                         ['ey nova', 'jey nova', 'ey nova', 'jey nova'])
        for token in ('hola-nova', 'oye-nova'):
            self.assertEqual(sum(',' in spanish_text(token, i) for i in range(9)), 3)

    def test_validate_phonemes_does_not_silently_drop(self):
        validate_phonemes(('ˈoʊ',), {'ˈ': [1], 'o': [2], 'ʊ': [3]})
        with self.assertRaises(ValueError):
            validate_phonemes(('ˈoʊ',), {'ˈ': [1], 'o': [2]})

    def test_romance_split_is_by_voice_and_covers_holdouts(self):
        identities = {}
        for name, split in ROMANCE_VOICES.items():
            identity = name.rsplit('-', 1)[0]
            self.assertEqual(identities.setdefault(identity, split), split)
        for split in ('validation', 'testing'):
            self.assertGreaterEqual(sum(value == split for value in identities.values()), 2)

    def test_splits_are_disjoint_and_cover_all_sets(self):
        voices = ["es_AR-daniela-high", "es_ES-carlfm-medium", "es_ES-davefx-medium",
                  "es_ES-sharvard-medium", "es_MX-ald-medium", "es_MX-ald-x_low",
                  "es_MX-claude-high"]
        self.assertEqual({spanish_split(v) for v in voices},
                         {"training", "validation", "testing"})
        self.assertEqual(spanish_split(voices[0]), spanish_split(voices[0]))
        self.assertEqual(spanish_split("es_MX-ald-medium"), spanish_split("es_MX-ald-x_low"))
        self.assertEqual(generator_split(17), generator_split(17))
        with self.assertRaises(ValueError):
            spanish_split("unknown")

    def test_smoke_near_misses_cover_all_splits(self):
        self.assertEqual({spanish_split(spanish_voice(i, 14)) for i in range(75)},
                         {"training", "validation", "testing"})
        self.assertEqual({generator_split(generator_speaker(i)) for i in range(75)},
                         {"training", "validation", "testing"})

    def test_restricted_getattr_rejects_other_objects_and_names(self):
        from piper_train.vits.models import SynthesizerTrn
        model = SynthesizerTrn.__new__(SynthesizerTrn)
        self.assertIs(restricted_getattr(model, "infer").__self__, model)
        with self.assertRaises(ValueError):
            restricted_getattr(model, "forward")
        with self.assertRaises(ValueError):
            restricted_getattr(object(), "infer")
        with self.assertRaises(ValueError):
            restricted_getattr(object(), "other")

    def test_audio_checks(self):
        self.assertIsNone(audio_error([0.1] * 6400, True))
        self.assertEqual(audio_error([0.0] * 6400, True), "silent")
        self.assertEqual(audio_error([1.0] * 6400, True), "clipped")
        self.assertEqual(audio_error([0.1] * 6399, True), "duration")
        self.assertEqual(audio_error([0.1] * 40001, True), "duration")
        self.assertIsNone(audio_error([0.1] * 100, False))


if __name__ == "__main__":
    unittest.main()
