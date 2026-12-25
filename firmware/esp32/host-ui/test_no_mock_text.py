#!/usr/bin/env python3
"""Keep mockup content out of firmware components."""

from pathlib import Path


samples = (
    "10:24",
    "Lunes, 18 de marzo",
    "02:16",
    "Enciende las luces de casa",
    "Hoy hace buen día",
    "Habrá sol y 22 grados.",
    "¡Un recordatorio!",
    "Añade leche a la lista de la compra.",
)
for path in Path("../components").rglob("*"):
    if path.suffix not in (".c", ".h"):
        continue
    text = path.read_text(encoding="utf-8")
    for sample in samples:
        if sample in text:
            raise AssertionError(f"{path}: mockup text {sample!r}")
print("no mockup text: PASS")
