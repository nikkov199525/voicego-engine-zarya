"""Offline installer shared by NVDA and the local command-line tool."""
import hashlib
import json
from pathlib import Path
import tarfile
import tempfile
from urllib.request import urlopen

def load_catalog(path):
    return json.loads(path.read_text(encoding="utf-8"))


CATALOG = load_catalog(Path(__file__).with_name("catalog.json")) if Path(__file__).with_name("catalog.json").is_file() else {}


def installed(root, voice):
    if voice != "sonya":
        return False
    required = ("meta.tsv", "unitdb.dat", "samples.pcm")
    return all((root / voice / name).is_file() for name in required)


def install(root, voice, archive=None, progress=lambda percent: None, *, spec=None):
    spec = spec or CATALOG[voice]
    root.mkdir(parents=True, exist_ok=True)
    target = root / voice
    if target.exists():
        raise FileExistsError(target)
    with tempfile.TemporaryDirectory(dir=root) as folder:
        stage = Path(folder) / voice
        stage.mkdir()
        if archive is None:
            archive = Path(folder) / "voice.tar.gz"
            with urlopen(spec["url"], timeout=90) as stream, archive.open("wb") as file:
                total = 0
                while data := stream.read(1024 * 1024):
                    total += len(data)
                    if total > spec["size"]:
                        raise ValueError("Неверный размер архива")
                    file.write(data)
                    progress(total * 90 // spec["size"])
        with archive.open("rb") as file:
            if hashlib.file_digest(file, "sha256").hexdigest() != spec["sha256"]:
                raise ValueError("Контрольная сумма пакета не совпала")
            file.seek(0)
            progress(95)
            with tarfile.open(fileobj=file, mode="r:gz") as tar:
                tar.extractall(stage, filter="data")
        if not installed(stage.parent, voice):
            raise ValueError("В архиве отсутствуют данные голоса")
        stage.rename(target)
    progress(100)

