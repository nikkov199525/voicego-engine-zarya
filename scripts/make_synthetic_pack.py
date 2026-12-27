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

PAY = 0x90
N_A = 0x9A7B
A_OFF = PAY
B_OFF = PAY + 0x269EC
C_OFF = PAY + 0x4D3D8
N_C = 0xA7D89
N_D = 0x9A85
D_OFF = PAY + 0x2EC9FC
E_OFF = PAY + 0x313410
F_OFF = PAY + 0x339E24
N_F = 0xAE8CE
NREC_OFF = PAY + 0x5F415C
REC10_OFF = PAY + 0x5F4160
SR = 22050
DUR_TICKS = 1200  # 120 ms


def code(b: int) -> int:
    return b - 0x23 if 0x23 <= b <= 0x7B else 88


def wildcard_key(b: int) -> int:
    # key = 89*(89*code(left)+code(cur))+code(right), left/right wildcard (88)
    return 89 * code(b) + 0xAA330


def fill_table(n: int, n_candidates: int, keys: list[int]) -> tuple[list[int], list[int]]:
    keys_out = [0xFFFFFFFF] * n
    offs_out = [len(keys)] * n
    for i, k in enumerate(keys):
        keys_out[i] = k
        offs_out[i] = i
    if len(keys) < n:
        offs_out[len(keys)] = len(keys)
    return keys_out, offs_out


def build_unitdb() -> bytes:
    phone_keys = sorted({wildcard_key(ord(ch)) for ch in ALPHABET})
    assert len(phone_keys) == len(ALPHABET)
    keys_a, offs_a = fill_table(N_A, N_C, phone_keys)
    keys_d, offs_d = fill_table(N_D, N_F, phone_keys)

    nrec = 1
    rec10_off = REC10_OFF
    rec20_off = rec10_off + ((nrec * 10 + 3) & ~3)
    size = rec20_off + nrec * 20
    buf = bytearray(size)

    def put_u32s(off: int, vals: list[int]) -> None:
        buf[off:off + 4 * len(vals)] = struct.pack("<%dI" % len(vals), *vals)

    put_u32s(NREC_OFF, [nrec])
    put_u32s(A_OFF, keys_a)
    put_u32s(B_OFF, offs_a)
    put_u32s(C_OFF, [0] * len(phone_keys) + [0] * (N_C - len(phone_keys)))
    put_u32s(D_OFF, keys_d)
    put_u32s(E_OFF, offs_d)
    put_u32s(F_OFF, [0] * len(phone_keys) + [0] * (N_F - len(phone_keys)))
    # rec10: ten feature bytes per record (left as zeros).
    # rec20: start/dur/flag dword + padding.
    start = 0
    buf[rec20_off:rec20_off + 4] = struct.pack("<I", start)
    buf[rec20_off + 4] = (DUR_TICKS >> 4) & 0xFF
    buf[rec20_off + 5] = ((DUR_TICKS & 0xF) << 4) & 0xFF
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
