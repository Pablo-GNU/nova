import unittest

from features import classify_transcript, clip_window_ms, source_split


class FeatureHelpersTests(unittest.TestCase):
    def test_transcripts(self):
        self.assertEqual(classify_transcript("Casanova era famoso"), (True, False))
        self.assertEqual(classify_transcript("¡HOLA, NOVA!"), (True, False))
        self.assertEqual(classify_transcript("oye nova ahora"), (True, True))
        self.assertEqual(classify_transcript("hey nova"), (True, False))
        self.assertEqual(classify_transcript("hola nora"), (False, False))
        self.assertEqual(classify_transcript("hola nueva"), (False, False))

    def test_split_mapping(self):
        self.assertEqual(source_split("train-00000-of-00030.parquet"), "training")
        self.assertEqual(source_split("dev-00000-of-00001.parquet"), "validation_ambient")
        self.assertEqual(source_split("test-00000-of-00001.parquet"), "testing_ambient")
        with self.assertRaises(ValueError):
            source_split("other.parquet")

    def test_window_covers_longest_jitter_and_sliding(self):
        self.assertEqual(clip_window_ms(2.5), 2800)
        self.assertEqual(clip_window_ms(1.0), 1300)
        with self.assertRaises(ValueError):
            clip_window_ms(0)


if __name__ == "__main__":
    unittest.main()
