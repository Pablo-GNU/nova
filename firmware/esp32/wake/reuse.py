#!/usr/bin/env python3
"""Hard-link accepted clips into a single-phrase run."""

import argparse
import os
import re
from collections import Counter
from pathlib import Path


def clip_identity(path):
    """Return the voice identity and numeric index from a generated filename."""
    try:
        prefix, index = path.stem.rsplit('_', 1)
        phrase, source, identity = prefix.split('_', 2)
    except ValueError as exc:
        raise ValueError(f'Invalid generated clip name: {path.name}') from exc
    if (path.suffix.lower() != '.wav' or source not in ('spanish', 'romance', 'libritts')
            or not phrase or not identity or not index.isdigit()):
        raise ValueError(f'Invalid generated clip name: {path.name}')
    if source != 'libritts':
        # Multiple qualities and speakers of a Piper voice must stay together.
        voice = re.sub(r'-speaker\d+$', '', identity)
        voice = re.sub(r'-(?:x_low|low|medium|high)$', '', voice)
    else:
        voice = identity
    return phrase, (source, voice), prefix, int(index), len(index)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--from', dest='sources', type=Path, nargs='+', required=True)
    parser.add_argument('--to', dest='destination', type=Path, required=True)
    args = parser.parse_args()
    sources = [source.resolve() for source in args.sources]
    destination = args.destination.resolve()
    if destination.exists() or any(destination.is_relative_to(source) for source in sources):
        parser.error('Destination must be new and outside the sources')
    if any(not (source / 'clips').is_dir() for source in sources):
        parser.error('Source has no clips directory')
    clips = []
    voices = {}
    used = set()
    for source in sources:
        for kind in ('positive', 'near_miss'):
            for split in ('training', 'validation', 'testing'):
                for path in sorted((source / 'clips' / kind / split).glob('*.wav')):
                    try:
                        phrase, voice, prefix, index, width = clip_identity(path)
                    except ValueError as exc:
                        parser.error(str(exc))
                    if kind == 'positive' and phrase not in ('oye-nova', 'hola-nova', 'hey-nova'):
                        parser.error(f'Unknown positive phrase: {path.name}')
                    previous = voices.setdefault(voice, split)
                    if previous != split:
                        parser.error(f'Voice {voice} has conflicting splits: {previous}, {split}')
                    target_kind = ('positive' if kind == 'positive' and phrase == 'oye-nova'
                                   else 'near_miss')
                    name = path.name
                    while (target_kind, split, name) in used:
                        index += 1
                        name = f'{prefix}_{index:0{width}d}{path.suffix}'
                    used.add((target_kind, split, name))
                    clips.append((path, target_kind, split, phrase, name))
    if not clips:
        parser.error('Sources contain no clips')
    destination.mkdir(parents=True)
    counts = Counter()
    for path, kind, split, phrase, name in clips:
        target = destination / 'clips' / kind / split / name
        target.parent.mkdir(parents=True, exist_ok=True)
        os.link(path, target)
        counts[kind, phrase, split] += 1
    for (kind, phrase, split), count in sorted(counts.items()):
        print(f'{kind} {phrase} {split}: {count}')


if __name__ == '__main__':
    main()
