"""Pure WAV identity, format, and decoded-bank budget checks."""
import argparse
from array import array
import hashlib
import io
import json
import math
from pathlib import Path, PurePosixPath
import re
import sys
import wave

ROOT = Path(__file__).resolve().parents[2]
AUDIO = ROOT / "assets/audio"

RATE = 44_100
# Match the shared catalogue and retained sample formats in engine/audio.
MAX_CUES = 256
MAX_FILES = 512
MAX_CLIP_SECONDS = 120
MAX_WAV_BYTES = 32 * 1024 * 1024
MAX_DECODED_BYTES = 128 * 1024 * 1024
SCORE = "pool_spa_01"
ROLES = {"quiet_pool", "quiet_air", "quiet_wade", "quiet_transition", SCORE}


def digest(data):
    return hashlib.sha256(data).hexdigest()


def clip_rate(clip):
    rate = clip.get("sample_rate", RATE)
    if type(rate) is not int or not 8000 <= rate <= 48000:
        raise ValueError(f"invalid explicit audio sample rate: {clip['file']}")
    return rate


def wav_record(data, clip, original):
    if len(data) > MAX_WAV_BYTES:
        raise ValueError(f"WAV exceeds 32 MiB: {clip['file']}")
    if len(data) < 12 or data[:4] != b"RIFF" or data[8:12] != b"WAVE" or int.from_bytes(data[4:8], "little") + 8 != len(data):
        raise ValueError(f"WAV RIFF size mismatch: {clip['file']}")
    with wave.open(io.BytesIO(data), "rb") as wav:
        channels, bits, rate, frames = (wav.getnchannels(), wav.getsampwidth() * 8,
                                      wav.getframerate(), wav.getnframes())
        expected = (2, 16, 48000) if clip["file"] == f"{SCORE}/01.wav" else (1, 16, clip_rate(clip))
        if (channels, bits, rate) != expected or not 0 < frames <= MAX_CLIP_SECONDS * rate:
            raise ValueError(f"WAV explicit format/duration mismatch: {clip['file']}")
        if len(wav.readframes(frames)) != frames * channels * 2:
            raise ValueError(f"WAV truncated sample data: {clip['file']}")
    if clip.get("expected_sha256", digest(data)) != digest(data):
        raise ValueError(f"pinned rendered WAV mismatch: {clip['file']}")
    return dict(file=clip["file"], source=clip["source"], source_file=clip["source_file"],
                source_file_sha256=digest(original), sha256=digest(data), frames=frames,
                sample_rate=rate, channels=channels, sample_bits=bits)


def preflight_bank(records):
    if len({r["file"] for r in records}) != len(records) or len(records) > MAX_FILES:
        raise ValueError("duplicate or over-budget audio bank WAV records")
    # Kira holds stereo f32. The score transport retains interleaved PCM16.
    decoded = sum(r["frames"] * (4 if r["file"] == f"{SCORE}/01.wav" else 8) for r in records)
    if decoded > MAX_DECODED_BYTES:
        raise ValueError("runtime audio catalog decoded budget exceeded")
    return decoded


def relative_path(value):
    path = PurePosixPath(value)
    if not value or path.is_absolute() or "\\" in value or any(
            part in ("", ".", "..") for part in value.split("/")):
        raise ValueError(f"unsafe audio-relative path: {value!r}")
    return path


def waveform_rms(name, audio_root=AUDIO, *, full_scale=32768):
    with wave.open(str(audio_root / name), "rb") as wav:
        values = array("h", wav.readframes(wav.getnframes()))
    if sys.byteorder != "little":
        values.byteswap()
    return math.sqrt(sum(value * value for value in values) / max(1, len(values))) / full_scale


def check_layers(recipe, record, takes):
    name = record["file"]
    layers = recipe.get("layers")
    if not isinstance(takes, dict) or not isinstance(layers, list) or not layers:
        raise ValueError(f"missing WAV takes or layers: {name}")
    for layer in layers:
        if (not isinstance(layer, list) or len(layer) != 6 or not isinstance(layer[0], str)
                or not all(type(x) in (float, int) and math.isfinite(x) for x in layer[1:])):
            raise ValueError(f"invalid WAV layer: {name}")
        stem, start, end, speed, _, offset = layer
        identity = takes.get(f"{stem}.wav")
        if (not isinstance(identity, str) or not re.fullmatch(r"[0-9a-f]{64}", identity)
                or not 0 <= start < end or speed <= 0 or offset < 0):
            raise ValueError(f"invalid source take or layer timing: {name}")
    if (f"{layers[0][0]}.wav" != record["source_file"]
            or takes.get(record["source_file"]) != record["source_file_sha256"]
            or recipe.get("expected_sha256") != record["sha256"]):
        raise ValueError(f"layered WAV take or output identity mismatch: {name}")


def audit(authoring, *, root=ROOT, audio_root=AUDIO):
    if ((audio_root / "catalog.json").stat().st_size > 256 * 1024
            or (audio_root / "provenance.json").stat().st_size > 1024 * 1024):
        raise ValueError("audio metadata exceeds runtime size limits")
    catalog = json.loads((audio_root / "catalog.json").read_text())
    provenance = json.loads((audio_root / "provenance.json").read_text())
    if catalog["format_version"] != 1 or provenance["format_version"] != 1:
        raise ValueError("unsupported audio manifest version")
    if provenance["sources"] != authoring["sources"]:
        raise ValueError("source provenance differs from authoring recipes")
    records = {record["file"]: record for record in provenance["files"]}
    clips = {clip["file"]: clip for clip in authoring["clips"]}
    if (len(records) != len(provenance["files"]) or len(clips) != len(authoring["clips"])
            or set(records) != set(clips)):
        raise ValueError("duplicate or missing WAV provenance")
    sources = {source["id"]: source for source in provenance["sources"]}
    cues = set()
    used = set()
    reserved = {f"{role}/{i:02d}.wav" for role in ROLES
                for i in range(1, 4 if role == "quiet_wade" else 2)}
    if sum(len(cue["files"]) for cue in catalog["cues"]) > MAX_FILES:
        raise ValueError("runtime audio catalog file reference budget exceeded")
    for cue in catalog["cues"]:
        if not re.fullmatch(r"[A-Za-z0-9_.-]{1,96}", cue["id"]) or cue["id"] in cues:
            raise ValueError(f"invalid or duplicate cue: {cue['id']}")
        cues.add(cue["id"])
        role = cue.get("role")
        if role is not None:
            if (role not in ROLES or role != cue["id"]
                    or cue["files"] != sorted(name for name in reserved if name.startswith(role + "/"))
                    or cue["gain"] <= 0 or cue["spatial"] != (role not in {"quiet_air", SCORE})
                    or cue["looping"] != (role in {"quiet_pool", "quiet_air", SCORE})):
                raise ValueError(f"invalid dedicated audio role: {role}")
        elif cue["id"] in ROLES or any(name.lower() in reserved for name in cue["files"]):
            raise ValueError(f"reserved audio in ordinary cue: {cue['id']}")
        if not math.isfinite(cue["gain"]) or not 0 <= cue["gain"] <= 1:
            raise ValueError(f"invalid cue gain: {cue['id']}")
        reference = cue.get("hearing_rms", 0)
        if type(reference) not in (int, float) or not math.isfinite(reference) or not 0 <= reference <= 1:
            raise ValueError(f"invalid cue hearing reference: {cue['id']}")
        if not cue["files"] or len(cue["files"]) > 8:
            raise ValueError(f"cue needs 1..8 variants: {cue['id']}")
        rms_values = []
        for name in cue["files"]:
            path = audio_root / relative_path(name)
            if (not path.resolve().is_relative_to(audio_root.resolve()) or not path.is_file()
                    or not 0 < path.stat().st_size <= MAX_WAV_BYTES):
                raise ValueError(f"invalid installed audio file: {name}")
            if name not in records:
                raise ValueError(f"untracked cue file: {name}")
            used.add(name)
            source = sources.get(clips[name]["source"], {})
            full_scale = source.get("rms_full_scale", 32768)
            # The alternate PCM16 reference applies only to pinned Git exports.
            if type(full_scale) is not int or (
                    full_scale != 32768 and (full_scale != 32767 or source.get("archive") != "git")):
                raise ValueError(f"invalid PCM16 RMS reference: {name}")
            rms_values.append(waveform_rms(name, audio_root, full_scale=full_scale))
        measured = max(rms_values)
        rms = cue.get("rms_amplitude", -1)
        if type(rms) not in (int, float) or not math.isfinite(rms) or abs(rms - measured) > 1e-6:
            raise ValueError(f"cue RMS differs from WAVs: {cue['id']}")
    if not ROLES.issubset(cues):
        raise ValueError("missing room or water sound")
    if used != set(records) or used != {p.relative_to(audio_root).as_posix() for p in audio_root.rglob("*.wav")}:
        raise ValueError("unreferenced WAV asset or provenance record")
    encoded_bytes = 0
    for name, record in records.items():
        data = (audio_root / name).read_bytes()
        if digest(data) != record["sha256"] or record["source"] not in sources:
            raise ValueError(f"WAV hash/provenance mismatch: {name}")
        recipe = clips[name]
        if record["source"] != recipe["source"] or record["source_file"] != recipe["source_file"]:
            raise ValueError(f"WAV source recipe mismatch: {name}")
        source = sources[record["source"]]
        if "layer_fields" in source or "layers" in recipe:
            check_layers(recipe, record, source.get("takes"))
        if source.get("archive") == "git" and not (
                re.fullmatch(r"[0-9a-f]{40}", source.get("commit", ""))
                and recipe["source_file"] == f"assets/audio/{name}"
                and recipe.get("expected_sha256") == record["source_file_sha256"] == record["sha256"]):
            raise ValueError(f"frozen WAV source identity mismatch: {name}")
        if recipe.get("resample") and record["source_file_sha256"] != recipe["resample"].get("source_sha256"):
            raise ValueError(f"WAV original source hash differs from conversion recipe: {name}")
        checked = wav_record(data, recipe, data)
        if any(checked[key] != record[key] for key in ("sample_rate", "sample_bits", "channels", "frames")):
            raise ValueError(f"WAV declared format/provenance mismatch: {name}")
        with wave.open(io.BytesIO(data), "rb") as wav:
            if (wav.getnchannels(), wav.getsampwidth(), wav.getframerate(), wav.getnframes()) != (
                    record["channels"], 2, clip_rate(recipe), record["frames"]):
                raise ValueError(f"WAV format mismatch: {name}")
            values = array("h", wav.readframes(wav.getnframes()))
            if sys.byteorder != "little":
                values.byteswap()
        for channel in range(record["channels"]):
            samples = values[channel::record["channels"]]
            if not samples or not 100 <= max(map(abs, samples)) <= 30_000:
                raise ValueError(f"WAV signal outside limits: {name}, channel {channel}")
            if not (recipe.get("crossfade_seconds") or recipe.get("loop_seam_check")):
                continue
            # A noise recording has natural adjacent-sample changes too. Compare
            # the boundary to the recording's derivative, not an arbitrary zero.
            step_rms = math.sqrt(sum((b - a) ** 2 for a, b in zip(samples, samples[1:]))
                                 / max(1, len(samples) - 1))
            if abs(samples[-1] - samples[0]) > max(512, step_rms * 8):
                raise ValueError(f"loop seam discontinuity: {name}")
        encoded_bytes += len(data)
    if len(cues) > MAX_CUES:
        raise ValueError("runtime audio catalog cue budget exceeded")
    decoded = preflight_bank(records.values())
    # Catch map typos without requiring any map bake or a decoder dependency.
    def inspect(value, source):
        if isinstance(value, dict):
            if (value.get("component") == "audio" or value.get("action") == "play_sound" or ("sound" in value and "spatial" in value)) and "sound" in value:
                if value["sound"] not in cues or value["sound"] in ROLES:
                    raise ValueError(f"{source}: unknown sound {value['sound']}")
            for child in value.values():
                inspect(child, source)
        elif isinstance(value, list):
            for child in value:
                inspect(child, source)
    paths = list((root / "maps/levels").glob("*.json"))
    paths += list((root / "tests/fixtures/native").glob("*.json"))
    paths += list((root / "maps/projects").glob("*/levels/*.json"))
    for path in paths:
        inspect(json.loads(path.read_text()), path.relative_to(root))
    print(f"Audio audit: {len(cues)} cues, {len(records)} WAVs, {encoded_bytes:,} bytes; "
          f"{decoded / 1048576:.2f} MiB retained samples; provenance and map cues valid")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--check", action="store_true", help="audit the shipped WAVs and cue references (the default)")
    parser.parse_args()
    authoring = json.loads((AUDIO / "authoring.json").read_text())
    audit(authoring)


if __name__ == "__main__":
    try:
        main()
    except (ValueError, OSError, KeyError, wave.Error) as error:
        raise SystemExit(f"Audio audit failed: {error}") from error
