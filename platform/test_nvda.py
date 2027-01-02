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
        if name in ("rate", "pitch", "volume", "voice"):
            getattr(self, "_set_" + name)(value)
        else:
            super().__setattr__(name, value)


for key in ("Voice", "Rate", "Pitch", "Volume"):
    setattr(Base, key + "Setting", lambda key=key: key)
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
            assert synth.supportedSettings == ("Voice", "Rate", "Pitch", "Volume")
            for voice in synth.availableVoices:
                synth.voice = voice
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
            normal_mode = commands["CharacterModeCommand"]()
            normal_mode.state = False

            def render(sequence):
                synth._player.data.clear()
                done.clear()
                synth.speak(sequence)
                assert done.wait(10)
                return bytes(synth._player.data)

            for sequence in ([char_mode, "и"], ["Здравствуйте"], ["Выполнение команды"]):
                synth.volume = 100
                full = memoryview(render(sequence)).cast("h")
                synth.volume = 50
                half = memoryview(render(sequence)).cast("h")
                assert len(full) == len(half) and any(half)
                assert all(abs(a - 2 * b) <= 1 for a, b in zip(full, half))
                assert max(map(abs, full)) <= 21000
            synth.volume = 100

            assert render(["Отчет сохранен"]) == render(["Отчёт сохранён"])
            assert render(["Shift+F10"]) == render(["Shift+F десять"])
            assert render(["Отменить", "действие"]) == render(["Отменить действие"])
            assert render(["Начните вводить", "текст."]) == render(["Начните вводить текст."])
            assert render(["Подключить", "устройство?"]) == render(["Подключить устройство?"])
            assert render(["Нажмите", "и удерживайте"]) == render(["Нажмите и удерживайте"])
            assert render(["Конец строки"]) == render(["Конец строки́"])
            assert render(["Пустые строки"]) == render(["Пустые стро́ки"])
            assert render(["Сохранить", pause, "текст"]) == render(["Сохранить"]) + bytes(4410) + render(["текст"])
            assert render(["Сохранить", "изменения?"]) == render(["Сохранить изменения?"])
            assert render(["А почему", "же?"]) == render(["А почему же?"])
            assert render(["Открыть", "меню?"]) == render(["Открыть меню?"])
            assert render(["До", "свидания."]) == render(["До свидания."])
            assert render(["До начала", "слова"]) == render(["До нача́ла сло́ва"])
            assert render(["Выделено", "23 слова"]) == render(["Выделено двадцать три сло́ва"])
            assert render(["1 сообщение"]) == render(["Одно сообщение"])
            title = "Выбор синтезатора"
            role = "диалог"
            phrase = render([title + " " + role])
            assert phrase and render([title + "  ", "  ", role]) == phrase
            assert render([title, " ", role]) == phrase
            assert render([title + "\x01" + role]) == phrase
            assert render(["Выбор", "синтезатора", role]) == phrase
            split = render([title]) + render([role])
            assert split != phrase
            indexes.clear()
            assert render([title, mark, role]) == split and indexes == [3]
            assert render([title, pause, role]) == render([title]) + bytes(4410) + render([role])
            pitch = commands["PitchCommand"]()
            pitch.settingName = "pitch"
            pitch.newValue = 50
            assert render([title, pitch, role]) == phrase
            pitch.newValue = 0
            low = render([pitch, role])
            assert any(low) and low != render([role])
            assert render([title, pitch, role]) == render([title]) + low
            assert render([title, "Б", role]) == render([title]) + render(["Б"]) + render([role])
            assert render([title, role]) == phrase
            print("NVDA phrase boundaries and pitch passed", flush=True)
            symbols = (''.join(map(chr, range(33, 127))) +
                       ''.join(map(chr, range(ord("А"), ord("я") + 1))) +
                       "Ёё₽€£№§…—±÷×√≤≥≠∞°©®™‰απ✓•❤🙂")
            for symbol in symbols:
                pcm = render([symbol])
                assert any(pcm), symbol
                assert render([" " + symbol + "  "]) == pcm, symbol
                assert render([char_mode, symbol]) == pcm, symbol
            for symbol in (" ", "\t", "\n", "\0"):
                assert any(render([char_mode, symbol])), repr(symbol)
            assert render([" "]) == render([char_mode, " "])
            assert render(["  "]) == b""
            assert render([char_mode, "Е\u0308и\u0306❤\ufe0f"]) == render([char_mode, "Ёй❤"])
            assert render([char_mode, "а\u0301?"]) == render([char_mode, "а?"])
            assert render([title, "а\u0301", role]) == render([title, "а", role])
            assert render(["Open 15 files"]) == render(["Open пятнадцать files"])
            assert render(["Save 15% today"]) == render(["Save пятнадцать процентов today"])
            assert render(["5 + 2 = 7"]) == render(["пять плюс два равно́ семь"])
            symbols = "Б? A@"
            expected = b"".join(render([symbol]) for symbol in symbols)
            assert render([char_mode, symbols, normal_mode, "слово"]) == expected + render(["слово"])
            print("NVDA character navigation passed", flush=True)
            synth.speak(["Проверка отмены. " * 100])
            synth.cancel()
            done.clear()
            synth.speak(["Продолжение."])
            assert done.wait(10)
        finally:
            synth.terminate()
            import _ctypes
            _ctypes.FreeLibrary(synth._dll._handle)
