import unittest

from check_clips import close_to_phrase, edit_distance, normalise, pending_samples


class CheckerTests(unittest.TestCase):
    def test_resume_only_transcribes_pending_samples(self):
        self.assertEqual(pending_samples(['a.wav', 'b.wav'], [{'path': 'a.wav'}]), ['b.wav'])
        with self.assertRaises(ValueError):
            pending_samples(['a.wav'], [{'path': 'other.wav'}])
        with self.assertRaises(ValueError):
            pending_samples(['a.wav'], [{'path': 'a.wav'}, {'path': 'a.wav'}])

    def test_normalisation(self):
        self.assertEqual(normalise('¡HÓLA, Nova!'), 'olanoba')
        self.assertEqual(normalise('Oye Llave'), 'oieiabe')
        self.assertEqual(normalise('Hey Nova'), 'einoba')

    def test_edit_distance(self):
        self.assertEqual(edit_distance('abc', 'abc'), 0)
        self.assertEqual(edit_distance('abc', 'ax'), 2)
        self.assertEqual(edit_distance('', 'abc'), 3)

    def test_close_phrases_and_boundary(self):
        self.assertTrue(close_to_phrase('hola-nova', 'Hola Nova'))
        self.assertTrue(close_to_phrase('hey-nova', 'Jey Nova'))
        self.assertTrue(close_to_phrase('oye-nova', 'Oye Nova'))
        self.assertTrue(close_to_phrase('hola-nova', 'ola nora'))
        self.assertFalse(close_to_phrase('hola-nova', 'we never'))
        with self.assertRaises(ValueError):
            close_to_phrase('unknown', 'hello')


if __name__ == '__main__':
    unittest.main()
