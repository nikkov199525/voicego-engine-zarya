import ctypes as c
from pathlib import Path

PCM = c.CFUNCTYPE(c.c_int, c.c_void_p, c.c_void_p, c.c_size_t)


def library_path():
    arch = "x86" if c.sizeof(c.c_void_p) == 4 else "x64"
    return Path(__file__).with_name("bin") / arch / "zarya_bridge.dll"


def load(path):
    dll = c.CDLL(str(path))
    dll.tts_open.argtypes = [c.c_char_p, c.c_char_p]
    dll.tts_open.restype = c.c_void_p
    dll.tts_close.argtypes = dll.tts_cancel.argtypes = [c.c_void_p]
    dll.tts_close.restype = dll.tts_cancel.restype = None
    dll.tts_speak.argtypes = [c.c_void_p, c.c_char_p, c.c_float, c.c_float, c.c_float,
                             c.c_char_p, PCM, c.c_void_p]
    dll.tts_speak.restype = c.c_int
    return dll


class Voice:
    def __init__(self, dll, root, voice):
        self.dll = dll
        self.handle = dll.tts_open(str(root).encode(), voice.encode())
        if not self.handle:
            raise RuntimeError(f"Ошибка загрузки голоса {voice}")

    def cancel(self):
        self.dll.tts_cancel(self.handle)

    def close(self):
        self.dll.tts_close(self.handle)
        self.handle = None

    def speak(self, text, rate, pitch, volume, preset, feed):
        errors = []
        if text == "\0":
            text = "нулевой символ"

        @PCM
        def callback(_, data, count):
            try:
                return 0 if feed(c.string_at(data, count * 2)) else 1
            except Exception as error:
                errors.append(error)
                return 1

        status = self.dll.tts_speak(self.handle, text.replace("\0", " ").encode(
            errors="replace"), rate, pitch, volume, preset.encode(), callback, None)
        if errors:
            raise errors[0]
        if status < 0:
            raise RuntimeError("Ошибка синтеза Zarya")
        return status == 0

