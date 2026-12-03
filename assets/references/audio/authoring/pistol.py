"""Original Places sidearm foley, generated offline for the game. MIT."""
from array import array
import io
import math
import random
import sys
import wave

RATE = 22_050


class Foley:
    """Mix independent bands and short resonances, with no external recordings."""

    def __init__(self, name, seconds, peak):
        self.random = random.Random(name + "/foley-2")
        self.samples = [0.0] * round(seconds * RATE)
        self.peak = peak

    def texture(self, at, seconds, start_band, end_band, level, *, attack=0.001, decay=3.2):
        """Filtered friction or air whose spectral centre can move over the gesture."""
        start = round(at * RATE)
        count = min(round(seconds * RATE), len(self.samples) - start)
        high = low = 0.0
        for i in range(count):
            t = i / RATE
            u = t / seconds
            floor, ceiling = (
                a + (b - a) * u for a, b in zip(start_band, end_band, strict=True)
            )
            white = self.random.uniform(-1.0, 1.0)
            high += -math.expm1(-math.tau * ceiling / RATE) * (white - high)
            low += -math.expm1(-math.tau * floor / RATE) * (high - low)
            envelope = min(1.0, t / attack) * (1.0 - u) ** 2 * math.exp(-decay * u)
            self.samples[start + i] += level * (high - low) * envelope

    def knock(self, at, level, partials):
        """A contact briefly excites a few unrelated damped modes."""
        start = round(at * RATE)
        for frequency, lifetime, weight in partials:
            count = min(round(lifetime * 5.0 * RATE), len(self.samples) - start)
            for i in range(count):
                t = i / RATE
                damping = math.exp(-t / lifetime)
                self.samples[start + i] += level * weight * damping * math.sin(
                    math.tau * frequency * t
                )

    def render(self):
        for index in range(round(0.008 * RATE)):
            self.samples[-1 - index] *= index / (0.008 * RATE)
        # Block slow accumulated bias before measuring and scaling the cue.
        previous = filtered = 0.0
        for index, sample in enumerate(self.samples):
            filtered = 0.995 * (filtered + sample - previous)
            self.samples[index] = filtered
            previous = sample
        scale = self.peak * 32767 / max(map(abs, self.samples))
        pcm = array("h", (round(value * scale) for value in self.samples))
        if sys.byteorder != "little":
            pcm.byteswap()
        result = io.BytesIO()
        with wave.open(result, "wb") as wav:
            wav.setparams((1, 2, RATE, len(pcm), "NONE", "not compressed"))
            wav.writeframes(pcm.tobytes())
        return result.getvalue()


def fire(sound):
    # A sharp air transient gives way to a short, much lower body. The
    # low-level diffuse tail ends before it can swamp the next action.
    sound.texture(0.0, 0.021, (470, 5900), (220, 2650), 1.40, attack=0.0004)
    sound.texture(0.001, 0.083, (60, 830), (32, 390), 2.15, attack=0.0013)
    sound.knock(0.002, 0.36, [(116, 0.027, 1.0), (214, 0.011, 0.4)])
    sound.texture(0.016, 0.106, (150, 1550), (65, 780), 0.55, attack=0.007)
    sound.texture(0.034, 0.090, (90, 1120), (60, 600), 0.27, attack=0.013)


def empty(sound):
    sound.texture(0.0, 0.014, (550, 4100), (460, 2350), 0.85, attack=0.0005)
    sound.knock(0.001, 0.25, [(532, 0.005, 1.0), (1693, 0.003, 0.48)])
    sound.texture(0.014, 0.022, (340, 2500), (260, 1700), 0.29)


def magazine_out(sound):
    sound.knock(0.001, 0.58, [(484, 0.006, 1.0), (1001, 0.004, 0.32)])
    sound.texture(0.004, 0.047, (340, 3300), (680, 2080), 0.85)
    sound.texture(0.024, 0.063, (120, 1380), (300, 1070), 0.48, attack=0.006, decay=0.8)
    sound.knock(0.054, 0.19, [(258, 0.009, 1.0), (819, 0.004, 0.31)])


def magazine_in(sound):
    sound.texture(0.0, 0.046, (430, 1800), (550, 3300), 0.37, attack=0.003)
    sound.texture(0.018, 0.028, (200, 3850), (140, 1990), 0.84, attack=0.0007)
    sound.knock(0.019, 0.66, [(238, 0.015, 1.0), (473, 0.011, 0.48), (1133, 0.005, 0.26)])
    sound.texture(0.033, 0.027, (650, 2700), (340, 1800), 0.31)


def slide(sound):
    sound.texture(0.0, 0.044, (490, 4200), (850, 2750), 0.77, attack=0.004, decay=0.7)
    sound.knock(0.025, 0.69, [(304, 0.009, 1.0), (958, 0.007, 0.51), (1561, 0.003, 0.24)])
    sound.texture(0.027, 0.034, (370, 4100), (260, 2480), 0.89, attack=0.0006)


def impact(sound):
    sound.texture(0.0, 0.029, (180, 4500), (120, 1620), 0.90, attack=0.0006)
    sound.knock(0.001, 0.31, [(198, 0.014, 1.0), (388, 0.009, 0.50)])
    sound.texture(0.008, 0.078, (270, 2410), (130, 1200), 0.44, attack=0.004)
    sound.texture(0.032, 0.036, (510, 3120), (360, 1470), 0.21)


def pickup(sound):
    sound.texture(0.0, 0.061, (170, 1700), (480, 2020), 0.67, attack=0.004)
    sound.texture(0.031, 0.071, (390, 2700), (220, 1300), 0.64, attack=0.004)
    sound.knock(0.026, 0.43, [(352, 0.012, 1.0), (659, 0.009, 0.41)])
    sound.knock(0.051, 0.20, [(474, 0.010, 1.0), (911, 0.005, 0.42)])


def casing(sound):
    sound.texture(0.0, 0.023, (810, 4980), (720, 3430), 0.45, attack=0.0005)
    sound.knock(0.001, 0.45, [(1431, 0.011, 1.0), (2243, 0.006, 0.46), (3591, 0.004, 0.23)])
    sound.knock(0.028, 0.14, [(1193, 0.008, 1.0), (2729, 0.005, 0.31)])
    sound.texture(0.047, 0.046, (300, 2000), (420, 1560), 0.16, attack=0.004)


SCORES = {
    "pistol_fire": (fire, 0.138, 0.78),
    "pistol_empty": (empty, 0.052, 0.33),
    "pistol_magazine_out": (magazine_out, 0.099, 0.43),
    "pistol_magazine_in": (magazine_in, 0.094, 0.50),
    "pistol_slide": (slide, 0.093, 0.45),
    "pistol_impact": (impact, 0.107, 0.38),
    "pistol_pickup": (pickup, 0.119, 0.35),
    "pistol_casing": (casing, 0.113, 0.22),
}


def render(name):
    score, seconds, peak = SCORES[name]
    sound = Foley(name, seconds, peak)
    score(sound)
    return sound.render()
