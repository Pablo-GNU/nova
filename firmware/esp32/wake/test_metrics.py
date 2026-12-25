import unittest

from metrics import (detections, false_activations_per_hour, merge_detections,
                     operating_point, parse_recording, sliding_mean, split_voice)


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

    def test_sliding_mean_and_refractory(self):
        self.assertEqual(sliding_mean([0.0, 0.6, 0.9, 0.6], 2), [0.3, 0.75, 0.75])
        self.assertEqual(sliding_mean([0.1], 2), [])
        self.assertEqual(detections([0.5, 0.6, 0.7, 0.8, 0.9], 0.5, 1, 2), [1, 3])
        with self.assertRaises(ValueError):
            sliding_mean([1], 0)
        with self.assertRaises(ValueError):
            detections([1], 0.5, 1, 0)

    def test_operating_point_grid_and_unmet(self):
        point = operating_point([[0.7, 0.7]], 3600, [[0.8], [0.4]], 1, 0)
        self.assertEqual(point, {'cutoff': 0.70, 'faph': 0.0, 'recall': 0.5,
                                 'qualified': True})
        point = operating_point([[1.0]], 3600, [[1.0]], 1, 0)
        self.assertEqual(point, {'cutoff': 0.99, 'faph': 1.0, 'recall': 1.0,
                                 'qualified': False})
        point = operating_point([[1.0], [1.0]], 3600, [[1.0]], 1, 0)
        self.assertEqual(point['faph'], 2.0)
        with self.assertRaises(ValueError):
            operating_point([], 0, [[1]], 1, 1)

    def test_false_activations_per_hour(self):
        self.assertEqual(false_activations_per_hour(3, 1800), 6)
        with self.assertRaises(ValueError):
            false_activations_per_hour(1, 0)

    def test_merge_repeated_detections(self):
        self.assertEqual(merge_detections([0.0, 0.1, 0.8, 2.0], 1.0), [0.0, 2.0])
        self.assertEqual(merge_detections([], 1.0), [])


if __name__ == "__main__":
    unittest.main()
