"""Build the Zarya NVDA add-on against this branch's common Rust engine."""
from argparse import ArgumentParser
import os
from pathlib import Path
import shutil
import subprocess
import zipfile

ROOT = Path(__file__).resolve().parents[1]
PLATFORM = ROOT / "platform"
PACK_FILES = ("meta.tsv", "unitdb.dat", "samples.pcm")
WINDOWS = {"x64": "x86_64-pc-windows-msvc", "x86": "i686-pc-windows-msvc"}
VERSION = "1.2.13"


def main():
    parser = ArgumentParser()
    parser.add_argument("--pack", type=Path, required=True, help="External sonya directory")
    parser.add_argument("--out", type=Path, default=ROOT / "dist" / f"Zarya-{VERSION}.nvda-addon")
    args = parser.parse_args()
    pack = args.pack.resolve()
    for name in PACK_FILES:
        if not (pack / name).is_file():
            raise FileNotFoundError(pack / name)
    env = os.environ.copy()
    toolchain = Path.home() / ".rustup/toolchains/stable-x86_64-pc-windows-msvc/bin"
    if not shutil.which("cargo") and (toolchain / "cargo.exe").is_file():
        env["PATH"] = str(toolchain) + os.pathsep + env["PATH"]
    target_dir = ROOT / "target" / "nvda"
    env["CARGO_TARGET_DIR"] = str(target_dir)
    manifest = PLATFORM / "native/zarya/Cargo.toml"
    for target in WINDOWS.values():
        subprocess.run(["cargo", "build", "--release", "--locked", "--manifest-path",
                        str(manifest), "--target", target], check=True, env=env)
    args.out.parent.mkdir(parents=True, exist_ok=True)
    with zipfile.ZipFile(args.out, "w", zipfile.ZIP_DEFLATED, strict_timestamps=False) as addon:
        for path in sorted((PLATFORM / "addon").rglob("*")):
            if path.is_file() and path.suffix in (".ini", ".py", ".json", ".html"):
                addon.write(path, path.relative_to(PLATFORM / "addon").as_posix())
        for name in PACK_FILES:
            addon.write(pack / name, "voices/sonya/" + name, compress_type=zipfile.ZIP_STORED)
        for name in ("extra_stress.tsv", "stress.zlex", "yo.zlex"):
            if (pack / name).is_file():
                addon.write(pack / name, "voices/sonya/" + name)
        addon.write(ROOT / "LICENSE-MIT", "LICENSE-MIT.txt")
        for arch, target in WINDOWS.items():
            addon.write(target_dir / target / "release/zarya_bridge.dll",
                        f"synthDrivers/zarya/bin/{arch}/zarya_bridge.dll")
    print(args.out)


if __name__ == "__main__":
    main()

