import unittest

from generate import NEGATIVE, POSITIVE, VOICES, spanish_voice
from features import classify_transcript
import features
from metrics import parse_recording


class SinglePhraseTests(unittest.TestCase):
    def test_phrase_and_voice_rotation(self):
        self.assertEqual(POSITIVE, [('oye-nova', 'oye nova')])
        self.assertEqual({spanish_voice(i, 1) for i in range(len(VOICES))}, set(VOICES))
        tokens = {token for token, _ in NEGATIVE}
        self.assertTrue({'hola-nova', 'hey-nova', 'oye-no-vamos', 'oye-nueva',
                         'oye-mamá', 'oye-Magnet', 'bueno-va', 'te-amo-mucho',
                         'saluda'} <= tokens)
        self.assertNotIn('oye-no-va', tokens)

    def test_real_and_transcripts(self):
        self.assertEqual(classify_transcript('hola nova'), (True, False))
        self.assertEqual(parse_recording('s_other_2m_1.wav'), ('s', 'other', '2m'))
        self.assertEqual(parse_recording('s_hola-nova_2m_1.wav'), ('s', 'hola nova', '2m'))
        self.assertEqual(features.recording_split('s_oye-nova_2m_1.wav'),
                         features.recording_split('s_oye-nova_2m_1.wav'))


if __name__ == '__main__':
    unittest.main()
