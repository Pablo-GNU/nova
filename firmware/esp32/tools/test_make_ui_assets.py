#!/usr/bin/env python3
"""Tests for deterministic pixel conversion helpers."""

import unittest

from PIL import Image

import make_ui_assets as assets


class PixelTests(unittest.TestCase):
    def test_pack_alpha_rows_and_rounding(self):
        image = Image.new("L", (3, 2))
        image.putdata([0, 128, 255, 255, 0, 128])
        self.assertEqual(assets.pack_alpha4(image), bytes([0x08, 0xf0, 0xf0, 0x80]))

    def test_rgb565(self):
        self.assertEqual(assets.rgb565(255, 0, 0), 0xf800)
        self.assertEqual(assets.rgb565(0, 255, 0), 0x07e0)
        self.assertEqual(assets.rgb565(0, 0, 255), 0x001f)
        self.assertEqual(assets.rgb565(255, 255, 255), 0xffff)

    def test_difference_including_alpha(self):
        a = Image.new("RGBA", (4, 3))
        b = a.copy()
        b.putpixel((1, 0), (0, 0, 0, 1))
        b.putpixel((3, 2), (5, 0, 0, 0))
        self.assertEqual(assets.difference_box(a, b), (1, 0, 4, 3))
        self.assertIsNone(assets.difference_box(a, a))


if __name__ == "__main__":
    unittest.main()
