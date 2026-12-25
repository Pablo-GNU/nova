import unittest
from pathlib import Path

from fetch_voices import destination_name, select_voice_keys


class FetchVoiceTests(unittest.TestCase):
    def test_candidate_set_covers_requested_languages(self):
        keys = select_voice_keys()
        self.assertEqual(len(keys), 15)
        self.assertEqual({key.split('-')[0] for key in keys},
                         {'ca_ES', 'el_GR', 'it_IT', 'pt_BR', 'pt_PT', 'ro_RO'})
        self.assertEqual(len(set(keys)), len(keys))

    def test_destinations_are_flat_and_card_is_unique(self):
        name = 'ca_ES-upc_ona-medium'
        self.assertEqual(destination_name(name, 'ca/ca_ES/upc_ona/medium/MODEL_CARD'),
                         f'{name}.MODEL_CARD')
        self.assertEqual(destination_name(name, f'ca/test/{name}.onnx'), f'{name}.onnx')
        self.assertEqual(destination_name(name, f'ca/test/{name}.onnx.json'),
                         f'{name}.onnx.json')
        with self.assertRaises(ValueError):
            destination_name(name, 'ca/test/unexpected')


if __name__ == '__main__':
    unittest.main()
