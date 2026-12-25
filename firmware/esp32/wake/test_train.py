import unittest
from pathlib import Path

from train import build_config, calibration_trim


class TrainTests(unittest.TestCase):
    def test_config_preserves_classes_and_ambient_limit(self):
        config = build_config(Path('/run/example'), Path('/negative'), 1720, [1000], [0.001], 32)
        self.assertEqual(config['clip_duration_ms'], 1720)
        self.assertIsNone(config['minimization_metric'])
        self.assertEqual(config['maximization_metric'], 'recall_at_operating_point')
        self.assertEqual(config['faph_limit'], 0.5)
        sets = {Path(item['features_dir']).name: item for item in config['features']}
        self.assertTrue(sets['positive']['truth'])
        self.assertFalse(sets['near_miss']['truth'])
        self.assertGreater(sets['near_miss']['penalty_weight'], sets['mls']['penalty_weight'])
        self.assertEqual(set(sets), {'positive', 'near_miss', 'mls', 'speech', 'dinner_party',
                                    'no_speech', 'dinner_party_eval'})

    def test_calibration_alignment_discards_only_incomplete_leading_frames(self):
        self.assertEqual(calibration_trim(211, 3), 1)
        self.assertEqual(calibration_trim(213, 3), 0)
        with self.assertRaises(ValueError):
            calibration_trim(2, 3)


if __name__ == '__main__':
    unittest.main()
