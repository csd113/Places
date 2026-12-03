"""Original Places one-shot sound effects. Offline mono PCM16, MIT."""
from array import array
import io
import math
import random
import sys
import wave

RATE = 22050
# (length, gain, voices). Each voice is (onset, pitch, decay, level, grain).
# Grains sound manufactured and short so rapid single clicks remain legible.
SCORES = {
    "pistol_fire": (.134, .58, [
        (.000, 177, .023, .52, .32), (.000, 660, .012, .64, .95),
        (.014, 325, .045, .30, .80), (.040, 2150, .025, .13, .60)]),
    "pistol_empty": (.056, .42, [
        (.000, 1240, .009, .50, .70), (.016, 3100, .009, .19, .30)]),
    "pistol_magazine_out": (.101, .45, [
        (.000, 410, .027, .26, .55), (.015, 1850, .014, .24, .74),
        (.044, 795, .017, .31, .55)]),
    "pistol_magazine_in": (.093, .47, [
        (.000, 950, .013, .24, .63), (.020, 440, .018, .55, .35),
        (.026, 2180, .023, .27, .46)]),
    "pistol_slide": (.100, .44, [
        (.000, 1250, .015, .45, .74), (.018, 655, .019, .38, .63),
        (.028, 2870, .026, .20, .40)]),
    "pistol_impact": (.119, .42, [
        (.000, 255, .023, .44, .90), (.011, 380, .039, .28, .70),
        (.031, 1750, .032, .15, .86)]),
    "pistol_pickup": (.153, .36, [
        (.000, 590, .036, .48, .14), (.033, 885, .054, .44, .12),
        (.044, 1760, .038, .20, .10)]),
    "pistol_casing": (.129, .39, [
        (.000, 2320, .032, .49, .17), (.012, 3635, .033, .22, .21),
        (.038, 2800, .027, .19, .13), (.073, 3950, .019, .10, .31)]),
}


def render(name):
    duration, _, voices = SCORES[name]
    rng = random.Random(name)
    samples = []
    previous = 0.0
    for index in range(round(duration * RATE)):
        time = index / RATE
        noise = rng.uniform(-1.0, 1.0)
        previous += .46 * (noise - previous)
        value = 0.0
        for onset, pitch, decay, gain, grain in voices:
            phase = time - onset
            if phase < 0.0:
                continue
            envelope = min(phase / .0025, 1.0) * math.exp(-3.4 * phase / decay)
            tone = math.sin(math.tau * pitch * (phase + .42 * phase * phase))
            value += envelope * gain * (grain * (noise - .46 * previous) + (1.0 - grain) * tone)
        tail = min((duration - time) / .006, 1.0)
        samples.append(value * max(tail, 0.0))
    peak = max(abs(sample) for sample in samples)
    pcm = array("h", (round(value * 27_800 / peak) for value in samples))
    if sys.byteorder != "little":
        pcm.byteswap()
    result = io.BytesIO()
    with wave.open(result, "wb") as wav:
        wav.setparams((1, 2, RATE, len(pcm), "NONE", "not compressed"))
        wav.writeframes(pcm.tobytes())
    return result.getvalue()
