"""Exercise the packaged drivers with real DLLs and a simulated NVDA audio device."""
import importlib
import logging
from pathlib import Path
import sys
import tempfile
from threading import Event
from types import SimpleNamespace
import zipfile

ROOT = Path(__file__).resolve().parents[1]
(ROOT / "build").mkdir(exist_ok=True)
done = Event()
indexes = []


class Audio:
    def __init__(self, channels, rate, bits, outputDevice):
        assert (channels, rate, bits) == (1, 22050, 16)
        self.data = bytearray()

    def feed(self, pcm):
        self.data.extend(pcm)

    def sync(self):
        pass

    idle = close = stop = sync

    def pause(self, switch):
        pass


class Base:
    def __getattr__(self, name):
        if name.startswith("available"):
            return getattr(self, "_getAvailable" + name[9:])()
        return getattr(self, "_get_" + name)()

    def __setattr__(self, name, value):
        if name in ("rate", "pitch", "volume", "variant", "voice"):
            getattr(self, "_set_" + name)(value)
        else:
            super().__setattr__(name, value)


for key in ("Voice", "Variant", "Rate", "Pitch", "Volume"):
    setattr(Base, key + "Setting", str)
commands = {key + "Command": type(key + "Command", (), {}) for key in
            ("Break", "CharacterMode", "Index", "Pitch", "Rate", "Volume")}
sys.modules["speech.commands"] = SimpleNamespace(**commands)
class Notification(SimpleNamespace):
    __hash__ = object.__hash__

sys.modules["synthDriverHandler"] = SimpleNamespace(
    SynthDriver=Base, VoiceInfo=lambda *args: args,
    synthDoneSpeaking=Notification(notify=lambda synth: done.set()),
    synthIndexReached=Notification(notify=lambda synth, index: indexes.append(index)))
sys.modules["nvwave"] = SimpleNamespace(WavePlayer=Audio)
sys.modules["logHandler"] = SimpleNamespace(log=logging.getLogger("test"))
sys.modules["config"] = SimpleNamespace(conf={"audio": {"outputDevice": ""}})

for file in (map(Path, sys.argv[1:]) if sys.argv[1:] else (ROOT / "dist").glob("*.nvda-addon")):
    with tempfile.TemporaryDirectory(dir=ROOT / "build", ignore_cleanup_errors=True) as temp:
        sys.path.insert(0, temp)
        with zipfile.ZipFile(file) as package:
            assert package.testzip() is None
            package.extractall(temp)
        engine = next((Path(temp) / "synthDrivers").iterdir()).name
        sys.modules.pop("synthDrivers", None)
        driver = importlib.import_module("synthDrivers." + engine)
        assert driver.voices_dir() == Path(temp) / "voices"
        assert driver.SynthDriver.check()
        synth = driver.SynthDriver()
        try:
            assert set(synth.availableVoices) == {path.name for path in driver.voices_dir().iterdir()}
            assert list(synth.availableVoices) == ["sonya"]
            assert len(synth.availableVariants) == 12
            for voice in synth.availableVoices:
                synth.voice = voice
                synth.variant = "warm"
                mark = commands["IndexCommand"]()
                mark.index = 3
                pause = commands["BreakCommand"]()
                pause.time = 100
                indexes.clear()
                done.clear()
                synth._player.data.clear()
                synth.speak(["Привет", mark, pause, "Проверка синтеза."])
                assert done.wait(10)
                assert indexes == [3] and len(synth._player.data) > 44100
                assert any(synth._player.data)
                print(engine, voice, len(synth._player.data), flush=True)
            char_mode = commands["CharacterModeCommand"]()
            char_mode.state = True
            synth._player.data.clear()
            done.clear()
            synth.speak([char_mode, "Б? A@"])
            assert done.wait(10)
            assert len(synth._player.data) > 16000 and any(synth._player.data)
            synth.speak(["Проверка отмены. " * 100])
            synth.cancel()
            done.clear()
            synth.speak(["Продолжение."])
            assert done.wait(10)
        finally:
            synth.terminate()
            import _ctypes
            _ctypes.FreeLibrary(synth._dll._handle)
