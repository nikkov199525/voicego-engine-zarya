from collections import OrderedDict
from pathlib import Path
from queue import Empty, Queue
from threading import RLock, Thread
from unicodedata import normalize

import config
import nvwave
from logHandler import log
from speech.commands import (BreakCommand, CharacterModeCommand, IndexCommand,
                             PitchCommand, RateCommand, VolumeCommand)
from synthDriverHandler import (SynthDriver as Base, VoiceInfo, synthDoneSpeaking,
                                synthIndexReached)

from . import native, packs


def voices_dir():
    return Path(__file__).resolve().parents[2] / "voices"


def speech_rate(percent):
    """Map the NVDA percentage to the calibrated voice rate multiplier."""
    legacy = 10 + 1.4 * max(0, min(100, percent))
    return 0.5 + legacy / 100 if legacy <= 50 else min(4.0, 1 + (legacy - 50) * 0.03)


def speech_parts(text, spelling):
    """Keep character navigation on the engine's isolated-symbol path."""
    text = normalize("NFC", text).replace("\ufe0e", "").replace("\ufe0f", "")
    if spelling:
        for i, char in enumerate(text):
            if char == "\u0301" and i and text[i - 1].isalpha():
                continue
            yield char
    elif len(text) == 1:
        yield text
    elif text.strip():
        # NVDA can surround a single item with whitespace in ordinary speech.
        yield text.replace("\x01", " ").strip()


class SynthDriver(Base):
    name = "zarya"
    description = "Zarya"
    supportedSettings = (Base.VoiceSetting(), Base.RateSetting(),
                         Base.PitchSetting(), Base.VolumeSetting())
    supportedCommands = {IndexCommand, BreakCommand, CharacterModeCommand,
                         RateCommand, PitchCommand, VolumeCommand}
    supportedNotifications = {synthIndexReached, synthDoneSpeaking}

    @classmethod
    def check(cls):
        return native.library_path().is_file() and any(
            packs.installed(voices_dir(), key) for key in packs.CATALOG)

    def __init__(self):
        self.rate = 40
        self.pitch = 50
        self.volume = 100
        self._voice = next(iter(self.availableVoices))
        self._dll = native.load(native.library_path())
        self._player = nvwave.WavePlayer(1, 22050, 16, outputDevice=config.conf["audio"]["outputDevice"])
        self._queue = Queue()
        self._lock = RLock()
        self._generation = 0
        self._terminated = False
        self._engine = None
        self._thread = Thread(target=self._worker, name="Zarya", daemon=True)
        self._thread.start()

    def _getAvailableVoices(self):
        return OrderedDict((key, VoiceInfo(key, info["name"], "ru_RU"))
                           for key, info in packs.CATALOG.items()
                           if packs.installed(voices_dir(), key))

    def _get_voice(self):
        return self._voice

    def _set_voice(self, value):
        if value in self.availableVoices and value != self._voice:
            self.cancel()
            self._voice = value

    def _get_rate(self):
        return self._rate

    def _set_rate(self, value):
        self._rate = value

    def _get_pitch(self):
        return self._pitch

    def _set_pitch(self, value):
        self._pitch = value

    def _get_volume(self):
        return self._volume

    def _set_volume(self, value):
        self._volume = value

    def speak(self, speechSequence):
        settings = {"rate": self.rate, "pitch": self.pitch, "volume": self.volume}
        parts = []
        spelling = False
        words = []

        def flush():
            if words:
                parts.append((" ".join(words), speech_rate(settings["rate"]),
                              2 ** ((settings["pitch"] - 50) / 50),
                              settings["volume"] / 100))
                words.clear()

        for item in speechSequence:
            if isinstance(item, str):
                # NVDA can send a label and its role as adjacent strings.
                # Preserve one contour across these, but keep isolated keys
                # on the character path, including whitespace in spelling.
                for text in speech_parts(item, spelling):
                    if not text or (words and not spelling and text.isspace()):
                        continue
                    isolated = (spelling or len(text) == 1 or
                                (len(text) == 2 and text[0].isalpha() and text[1] == "\u0301"))
                    if isolated:
                        flush()
                    words.append(text)
                    if isolated:
                        flush()
            elif isinstance(item, CharacterModeCommand):
                spelling = item.state
            elif isinstance(item, (RateCommand, PitchCommand, VolumeCommand)):
                if settings[item.settingName] != item.newValue:
                    flush()
                    settings[item.settingName] = item.newValue
            elif isinstance(item, (IndexCommand, BreakCommand)):
                flush()
                parts.append(item)
        flush()
        with self._lock:
            if not self._terminated:
                self._queue.put((self._generation, self._voice, parts))

    def _worker(self):
        current = None
        while (job := self._queue.get()) is not None:
            generation, voice, parts = job
            if generation != self._generation:
                continue
            try:
                if voice != current:
                    with self._lock:
                        if self._engine:
                            self._engine.close()
                        self._engine = current = None
                    new_engine = native.Voice(self._dll, voices_dir(), voice)
                    with self._lock:
                        self._engine = new_engine
                        current = voice
                self._play(generation, parts)
            except Exception:
                log.exception("Zarya speech failed")
            with self._lock:
                if generation == self._generation and not self._terminated:
                    synthDoneSpeaking.notify(synth=self)
        if self._engine:
            self._engine.close()

    def _play(self, generation, parts):
        def feed(data):
            if generation != self._generation:
                return False
            self._player.feed(data)
            return generation == self._generation

        for part in parts:
            if generation != self._generation:
                return
            if isinstance(part, IndexCommand):
                self._player.sync()
                if generation == self._generation:
                    synthIndexReached.notify(synth=self, index=part.index)
            elif isinstance(part, BreakCommand):
                remaining = max(0, round(part.time * 22.05))
                while remaining:
                    count = min(remaining, 512)
                    if not feed(bytes(2 * count)):
                        return
                    remaining -= count
            elif not self._engine.speak(*part, feed):
                return
        if generation == self._generation:
            self._player.idle()

    def pause(self, switch):
        self._player.pause(switch)

    def cancel(self):
        with self._lock:
            self._generation += 1
            if self._engine:
                self._engine.cancel()
            while True:
                try:
                    self._queue.get_nowait()
                except Empty:
                    break
            self._player.stop()

    def terminate(self):
        with self._lock:
            self._terminated = True
            self.cancel()
            self._queue.put(None)
        self._thread.join()
        self._player.close()

