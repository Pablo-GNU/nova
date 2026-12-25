"""Generate the host decision fixture from the reference metrics implementation."""

from pathlib import Path

from metrics import detections


def array(name, values):
    lines = ["    " + ", ".join(str(v) for v in values[i:i + 16]) + ","
             for i in range(0, len(values), 16)]
    return f"static const uint8_t {name}[] = {{\n" + "\n".join(lines) + "\n};\n"


def main():
    state = 12345
    outputs = []
    for _ in range(512):
        state = (state * 1664525 + 1013904223) & 0xffffffff
        outputs.append(state >> 24)
    indices = set(detections([value / 256 for value in outputs], 128 / 256, 5, 25))
    expected = [int(i in indices) for i in range(len(outputs))]
    content = ("#ifndef WAKE_DECIDE_FIXTURE_H\n#define WAKE_DECIDE_FIXTURE_H\n\n"
               "#include <stdint.h>\n\n#define FIXTURE_CUTOFF 128\n\n"
               + array("fixture_outputs", outputs) + "\n"
               + array("fixture_detections", expected) + "\n#endif\n")
    target = Path(__file__).resolve().parent.parent / "host" / "wake_decide_fixture.h"
    target.write_text(content, encoding="utf-8")


if __name__ == "__main__":
    main()
