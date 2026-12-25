#!/usr/bin/env python3
"""Fetch the approved Piper voices without replacing existing files."""

import hashlib
import json
import os
import subprocess
import tempfile
from pathlib import Path
from urllib.parse import quote

ROOT = Path(__file__).resolve().parents[3]
WAKE = ROOT / "target/wake"
BASE = "https://huggingface.co/rhasspy/piper-voices/resolve/main/"


def select_voice_keys():
    return ("ca_ES-upc_ona-medium", "ca_ES-upc_ona-x_low", "ca_ES-upc_pau-x_low",
            "el_GR-joy-medium", "el_GR-rapunzelina-low", "el_GR-rapunzelina-medium",
            "it_IT-paola-medium", "it_IT-riccardo-x_low", "it_IT-serena-medium",
            "pt_BR-cadu-medium", "pt_BR-edresson-medium", "pt_BR-faber-medium",
            "pt_BR-jeff-medium", "pt_PT-tugão-medium", "ro_RO-mihai-medium")


def destination_name(key, remote):
    name = Path(remote).name
    if name == "MODEL_CARD":
        return key + ".MODEL_CARD"
    if name in (key + ".onnx", key + ".onnx.json"):
        return name
    raise ValueError(f"Unexpected manifest file: {remote}")


def valid_file(path, info):
    digest = hashlib.md5(usedforsecurity=False)
    with path.open("rb") as source:
        for chunk in iter(lambda: source.read(1024 * 1024), b""):
            digest.update(chunk)
    return path.stat().st_size == info["size_bytes"] and digest.hexdigest() == info["md5_digest"]


def main():
    voices = WAKE / "voices"
    staging = WAKE / "run/voice_downloads"
    staging.mkdir(parents=True, exist_ok=True)
    manifest = json.loads((voices / "voices.json").read_text())
    skipped = []
    for key in select_voice_keys():
        files = manifest[key]["files"]
        if len(files) != 3:
            raise ValueError(f"Expected three files for {key}")
        prepared = []
        missing = False
        for remote, info in files.items():
            target = voices / destination_name(key, remote)
            if target.exists():
                if not valid_file(target, info):
                    raise ValueError(f"Existing voice file does not match manifest: {target}")
                prepared.append((None, target))
                continue
            fd, stage_name = tempfile.mkstemp(prefix=key + "-", dir=staging)
            os.close(fd)
            stage = Path(stage_name)
            url = BASE + quote(remote, safe="/")
            command = ["curl", "--fail", "--location", "--silent", "--show-error",
                       "--max-time", "110", "--output", str(stage), "--write-out",
                       "%{http_code}", url]
            result = subprocess.run(command, capture_output=True, text=True, check=False)
            if result.returncode:
                if result.stdout.strip() in ("404", "410"):
                    print(f"Missing upstream: {remote}", flush=True)
                    skipped.append(key)
                    missing = True
                    break
                raise RuntimeError(f"curl failed for {remote}: {result.stderr.strip()} "
                                   f"(exit {result.returncode}, HTTP {result.stdout.strip()})")
            if not valid_file(stage, info):
                raise ValueError(f"Downloaded file failed manifest size/MD5 check: {remote}")
            prepared.append((stage, target))
        if missing:
            continue
        for stage, target in prepared:
            if stage is not None:
                os.link(stage, target)
        print(f"Verified {key}", flush=True)
    print("Skipped missing voices:", ", ".join(skipped) if skipped else "none")


if __name__ == "__main__":
    main()
