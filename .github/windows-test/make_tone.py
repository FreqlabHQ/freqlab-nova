# Writes a 3-second, 48 kHz stereo 440 Hz tone at -12 dBFS (16-bit WAV).
import math
import struct
import sys
import wave

RATE = 48000
SECONDS = 3
AMPLITUDE = 10 ** (-12 / 20)

with wave.open(sys.argv[1], "wb") as out:
    out.setnchannels(2)
    out.setsampwidth(2)
    out.setframerate(RATE)
    frames = bytearray()
    for n in range(RATE * SECONDS):
        value = int(AMPLITUDE * 32767 * math.sin(2 * math.pi * 440 * n / RATE))
        frames += struct.pack("<hh", value, value)
    out.writeframes(bytes(frames))
