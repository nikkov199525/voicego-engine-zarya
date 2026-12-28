#!/usr/bin/env python3
"""Write a minimal deterministic synthetic Zarya voice pack for smoke tests.

Usage: scripts/make_synthetic_pack.py <pack_dir> [voice_name]

The pack uses the real unit database layout (docs/VOICE_PACK.md) with one
short synthetic sine unit mapped to every raw phone through the wildcard
context key, so the CLI and C ABI can be exercised without private voice
recordings.  It contains no speech and no third-party data.
"""
import math
import os
import struct
import sys

# Raw phone alphabet (docs/VOICE_PACK.md).
ALPHABET = "JYIHaAyiuU^$@oOeEPpBbTtDdKkGgFfVvXxCcswzWSqQZhNnRrMmLlj?#"
assert len(ALPHABET) == 57

SR = 22050
DUR_TICKS = 1200  # 120 ms


def code(b: int) -> int:
    return b - ord('#') if ord('#') <= b < ord('#') + 89 else 88


def wildcard_key(b: int) -> int:
    # key = 89*(89*code(left)+code(cur))+code(right), left/right wildcard (88)
    return 89 * (89 * 88 + code(b)) + 88


def build_unitdb() -> bytes:
    phone_keys = sorted({wildcard_key(ord(ch)) for ch in ALPHABET})
    assert len(phone_keys) == len(ALPHABET)
    count = len(phone_keys)
    buf = bytearray(b"ZARYAUB1")
    buf.extend(struct.pack("<5I", count, count, count, count, 1))
    for _ in range(2):
        buf.extend(struct.pack(f"<{count}I", *phone_keys))
        buf.extend(struct.pack(f"<{count}I", *range(count)))
        buf.extend(bytes(4 * count))
    buf.extend(bytes(12))  # Ten feature bytes, aligned to four bytes.
    record = bytearray(20)
    record[4] = DUR_TICKS >> 4
    record[5] = (DUR_TICKS & 15) << 4
    buf.extend(record)
    return bytes(buf)


def build_samples() -> bytes:
    n = (DUR_TICKS * SR + 5000) // 10000
    out = bytearray()
    for i in range(n):
        env = 0.5 - 0.5 * math.cos(2.0 * math.pi * i / max(1, n - 1))
        s = int(9000.0 * env * math.sin(2.0 * math.pi * 150.0 * i / SR))
        out += struct.pack("<h", s)
    return bytes(out)


def main() -> int:
    if len(sys.argv) < 2:
        print("usage: make_synthetic_pack.py <pack_dir> [voice_name]", file=sys.stderr)
        return 2
    pack_dir = sys.argv[1]
    name = sys.argv[2] if len(sys.argv) > 2 else "sonya"
    os.makedirs(pack_dir, exist_ok=True)
    with open(os.path.join(pack_dir, "meta.tsv"), "w", encoding="utf-8") as f:
        f.write(
            f"name\t{name}\n"
            "language\tru\n"
            f"sample_rate\t{SR}\n"
            "channels\t1\n"
            "sample_format\ts16le\n"
            "engine\tzarya\n"
            "version\t0.1.0\n"
        )
    with open(os.path.join(pack_dir, "unitdb.dat"), "wb") as f:
        f.write(build_unitdb())
    with open(os.path.join(pack_dir, "samples.pcm"), "wb") as f:
        f.write(build_samples())
    print(f"wrote synthetic pack {pack_dir}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
