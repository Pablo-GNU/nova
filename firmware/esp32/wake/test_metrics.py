import unittest

from metrics import false_activations_per_hour, merge_detections, parse_recording, split_voice


class MetricsTests(unittest.TestCase):
    def test_voice_split_is_stable_and_uses_whole_voice(self):
        voices = [f"voice-{i}" for i in range(100)]
        splits = {voice: split_voice(voice) for voice in voices}
        self.assertEqual(splits, {voice: split_voice(voice) for voice in voices})
        self.assertEqual(set(splits.values()), {"training", "validation", "testing"})

    def test_recording_name(self):
        self.assertEqual(parse_recording("maria_hola-nova_2m_12.wav"),
                         ("maria", "hola nova", "2m"))
        with self.assertRaises(ValueError):
            parse_recording("bad.wav")

    def test_false_activations_per_hour(self):
        self.assertEqual(false_activations_per_hour(3, 1800), 6)
        with self.assertRaises(ValueError):
            false_activations_per_hour(1, 0)

    def test_merge_repeated_detections(self):
        self.assertEqual(merge_detections([0.0, 0.1, 0.8, 2.0], 1.0), [0.0, 2.0])
        self.assertEqual(merge_detections([], 1.0), [])


if __name__ == "__main__":
    unittest.main()
