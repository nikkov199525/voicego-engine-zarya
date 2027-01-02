"""Build the Zarya Android TextToSpeech APK from shared engine sources."""
from argparse import ArgumentParser
import os
from pathlib import Path
import secrets
import shutil
import subprocess
from tempfile import TemporaryDirectory
import zipfile

ROOT = Path(__file__).resolve().parents[1]
PLATFORM = ROOT / "platform"
APP = PLATFORM / "app"
PACK_FILES = ("meta.tsv", "unitdb.dat", "samples.pcm")
VERSION = "1.2.16"
ABIS = {
    "arm64-v8a": "aarch64-linux-android",
    "armeabi-v7a": "armv7-linux-androideabi",
    "x86_64": "x86_64-linux-android",
    "x86": "i686-linux-android",
}


def main():
    parser = ArgumentParser()
    parser.add_argument("--pack", type=Path, required=True, help="External sonya directory")
    parser.add_argument("--out", type=Path, default=ROOT / "dist" / f"Zarya-{VERSION}.apk")
    parser.add_argument("--keystore", type=Path)
    parser.add_argument("--password-file", type=Path)
    args = parser.parse_args()
    if bool(args.keystore) != bool(args.password_file):
        parser.error("--keystore requires --password-file")
    work = ROOT / "build" / "android"
    work.mkdir(parents=True, exist_ok=True)
    # Each intermediate APK includes the full voice. Keep signing keys
    # and compiled libraries outside this short-lived staging directory.
    with TemporaryDirectory(dir=work) as staging:
        build(args, work, Path(staging))


def build(args, work, staging):
    pack = args.pack.resolve()
    for name in PACK_FILES:
        if not (pack / name).is_file():
            raise FileNotFoundError(pack / name)
    sdk = Path(os.environ.get("ANDROID_HOME", Path(os.environ["LOCALAPPDATA"]) / "Android/Sdk"))
    java = Path(os.environ.get("JAVA_HOME", "C:/Program Files/Android/Android Studio/jbr"))
    tools = sdk / "build-tools/36.0.0"
    ndk = sdk / "ndk/28.2.13676358/toolchains/llvm/prebuilt/windows-x86_64/bin"
    api = sdk / "platforms/android-35/android.jar"
    env = os.environ.copy()
    env["JAVA_HOME"] = str(java)
    toolchain = Path.home() / ".rustup/toolchains/stable-x86_64-pc-windows-msvc/bin"
    if not shutil.which("cargo") and (toolchain / "cargo.exe").is_file():
        env["PATH"] = str(toolchain) + os.pathsep + env["PATH"]
    classes = staging / "classes"
    classes.mkdir()
    resources, unsigned, aligned = (staging / name for name in ("compiled.zip", "unsigned.apk", "aligned.apk"))

    def run(*cmd, extra_env=None):
        subprocess.run([str(x) for x in cmd], check=True, env=extra_env or env, cwd=ROOT)

    run(tools / "aapt2.exe", "compile", "--dir", APP / "res", "-o", resources)
    run(tools / "aapt2.exe", "link", "-I", api, "--manifest", APP / "AndroidManifest.xml",
        "--min-sdk-version", 23, "--target-sdk-version", 35, "--version-code", 19,
        "--version-name", VERSION, "-o", unsigned, resources)
    run(java / "bin/javac.exe", "-encoding", "UTF-8", "--release", 11, "-classpath", api,
        "-d", classes, *APP.rglob("*.java"))
    run(tools / "d8.bat", "--release", "--min-api", 23, "--lib", api, "--output", staging,
        *classes.rglob("*.class"))
    target_dir = ROOT / "target" / "android"
    env["CARGO_TARGET_DIR"] = str(target_dir)
    manifest = PLATFORM / "native/zarya/Cargo.toml"
    with zipfile.ZipFile(unsigned, "a", zipfile.ZIP_DEFLATED, strict_timestamps=False) as apk:
        apk.write(staging / "classes.dex", "classes.dex")
        apk.write(PLATFORM / "catalog.json", "assets/catalog.json")
        for name in PACK_FILES:
            apk.write(pack / name, f"assets/voices/sonya/{name}", compress_type=zipfile.ZIP_STORED)
        for name in ("extra_stress.tsv", "stress.zlex", "yo.zlex"):
            if (pack / name).is_file():
                apk.write(pack / name, "assets/voices/sonya/" + name)
        apk.write(ROOT / "LICENSE-MIT", "assets/LICENSE-MIT.txt")
        for abi, target in ABIS.items():
            compiler = target.replace("armv7-", "armv7a-") + "23"
            cargo_env = env.copy()
            cargo_env["CARGO_TARGET_" + target.upper().replace("-", "_") + "_LINKER"] = str(ndk / (compiler + "-clang.cmd"))
            run("cargo", "build", "--release", "--locked", "--manifest-path", manifest,
                "--target", target, extra_env=cargo_env)
            library = target_dir / target / "release/libzarya_bridge.a"
            jni = work / abi / "libzarya_jni.so"
            jni.parent.mkdir(parents=True, exist_ok=True)
            run(ndk / "clang.exe", "--target=" + compiler, "-I", PLATFORM / "include",
                "-shared", "-Oz", "-Wl,--no-undefined,-z,max-page-size=16384",
                APP / "cpp/bridge.c", library, "-ldl", "-lm", "-llog", "-Wl,--exclude-libs,ALL", "-s", "-o", jni)
            apk.write(jni, f"lib/{abi}/{jni.name}", zipfile.ZIP_STORED)
    run(tools / "zipalign.exe", "-f", "-P", "16", 4, unsigned, aligned)
    key = args.keystore or work / "zarya.p12"
    password = args.password_file or work / "zarya-password.txt"
    if args.keystore is None and not key.exists():
        if not password.exists():
            password.write_text(secrets.token_hex(24), encoding="ascii")
        env["ZARYA_KEY_PASSWORD"] = password.read_text(encoding="ascii").strip()
        run(java / "bin/keytool.exe", "-genkeypair", "-alias", "zarya", "-keystore", key,
            "-storepass:env", "ZARYA_KEY_PASSWORD", "-keyalg", "RSA", "-keysize", 3072,
            "-validity", 10000, "-dname", "CN=Zarya")
    env["ZARYA_KEY_PASSWORD"] = password.read_text(encoding="ascii").strip()
    args.out.parent.mkdir(parents=True, exist_ok=True)
    run(tools / "apksigner.bat", "sign", "--ks", key, "--ks-pass", "env:ZARYA_KEY_PASSWORD",
        "--v4-signing-enabled", "false", "--out", args.out, aligned)
    run(tools / "apksigner.bat", "verify", "--verbose", args.out)
    run(tools / "zipalign.exe", "-c", "-P", "16", 4, args.out)
    print(args.out)


if __name__ == "__main__":
    main()

