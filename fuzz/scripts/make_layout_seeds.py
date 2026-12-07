#!/usr/bin/env python3
"""Writes the seed corpus of the `layout_flex_grid` target
(fuzz/corpus/layout_flex_grid/). Every byte string is a valid input for the
generator in fuzz/src/layout.rs, so the seeds are deterministic random
operation streams of several sizes, with the open-element operation made
more likely so that the documents nest. Output is deterministic.

Usage: python3 fuzz/scripts/make_layout_seeds.py   (from anywhere)
"""

import hashlib
import os
import random
import shutil

FUZZ = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
OUT = os.path.join(FUZZ, "corpus", "layout_flex_grid")


def seed(rng, length):
    out = bytearray([rng.randrange(32)])  # flags: quirks, two viewports
    while len(out) < length:
        op = rng.choice([0, 1, 2, 3, 0, 1, 4, 5, 6, 7, 8])
        out.append(op)
        # Operation arguments: tag, class, declaration count and
        # declarations; random bytes are valid for all of them.
        out.extend(rng.randrange(256) for _ in range(rng.randrange(2, 24)))
    return bytes(out[:length])


def main():
    rng = random.Random(0xF1E7)
    if os.path.isdir(OUT):
        shutil.rmtree(OUT)
    os.makedirs(OUT)
    for length in [8, 16, 32, 64, 64, 128, 128, 256, 256, 512, 512, 1024, 2048] * 3:
        payload = seed(rng, length)
        name = hashlib.sha1(payload).hexdigest()[:16]
        with open(os.path.join(OUT, name), "wb") as f:
            f.write(payload)
    print(f"layout_flex_grid: {len(os.listdir(OUT))} seeds")


if __name__ == "__main__":
    main()
