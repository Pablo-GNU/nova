import unittest

from generate import (audio_error, generator_speaker, generator_split, restricted_getattr,
                      spanish_split, spanish_voice)


class GenerationTests(unittest.TestCase):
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
