# Places sound library

The runtime reads one `catalog.json` and the committed PCM WAVs in this
directory. No generation or download is needed. The 71 cues contain 119
file references to 115 unique WAVs totalling 33,502,462 bytes.

Imported source recordings are **CC0-1.0**, verified against the authors' linked
primary pages on October 16, 2026, with the intercom addition checked November 5, 2026.
Original Places ambience, effects and instrumental music use
the repository MIT license and retain their offline recipes. Credit Kenney, rubberduck, OwlishMedia, TinyWorlds,
Peludo, Longor, isaiah658, csaszi and GrimmReaperSounds. Peludo's requested project reference is
<https://rnan.itch.io/>. Retain this directory's provenance and license records
when distributing the library with Places.

- `catalog.json` sets cue IDs, roles, variant files, linear gains, RMS,
  looping and spatial defaults. File names are relative to this directory.
- `provenance.json` identifies authors, sources, licences, exact archive
  members, source and output SHA-256, sample formats and frame counts.
- `authoring.json` records source selections, trims and crossfades.
- `licenses/` contains the original Kenney notices and source credits.

See [the audio asset guide](https://github.com/csd113/Places/blob/29e12d9aa52b6c54f1d5d2d46cf8a524cf5862f7/docs/assets/AUDIO.md) for historical cue purposes, examples and measurements. Its old import
commands are no longer maintained.

From the checkout, `python3 assets/inspection/audio.py --check` verifies the
committed WAVs, provenance and authored cue references without generating files.

## Playback and memory

The [native mixer](../../src/engine/audio/native.rs) preloads 66 general cues.
Aliases reuse the same decoded recording. The shared samples take 67,241,680
bytes. A level selects the remaining five roles through
[room and water controls](../../docs/EDITOR.md#room-and-water-audio).
Their samples load on scene installation and retire on unload. The automatic
voices and contacts use the ordinary 64-voice budget. The score has one
dedicated stereo cursor and no spatial or room processing.

All 115 recordings together occupy 91,518,248 bytes of retained samples
within a 128 MiB library budget. Count eight bytes per decoded Kira frame
and four per packed stereo music frame. Validation and loading handle one
encoded file at a time. During score installation the 14,157,164-byte WAV
briefly coexists with its 14,157,120-byte PCM payload. Decoder scratch,
voice controls and delay lines are separate from the retained sample count.

The [catalog reader](../../src/engine/audio/catalog.rs) admits up to 256
cues, 512 file references and eight variants per cue. Catalog and provenance
limits are 256 KiB and 1 MiB. A WAV must be a confined regular file of
at most 32 MiB, PCM16 at 8–48 kHz, lasting at most 120 seconds. Spatial
recordings are mono. The score uses two channels at 48 kHz.

## Room and water selections

The original OpenAI Sound takes are edited offline. The quiet wading
variants combine the water movement with the three corresponding CC0
rubberduck wet contacts. Each loop repeats the entire rendered file
without rescheduling or an extra fade at the wrap.

| Role | Recording | Mix at default player levels |
| --- | --- | --- |
| `quiet_pool` | 27 s of tile-edge movement and circulation | Ambient 0.16 × 0.20, full to 1.25 m, silent at 7 m |
| `quiet_air` | 321,891 frames of diffuse ventilation at 16 kHz | Ambient 0.065, non-positional |
| `quiet_wade` | Three half-second damp contacts | Effects 0.31 × 0.70 × walking or crouching gain |
| `quiet_transition` | 0.97 s displacement | Effects 0.38 × 0.40 entering or 0.25 leaving |
| `pool_spa_01` | 73.735 s of felt keys and soft pads | Dry stereo 0.065 × Music 0.50 |

Dry near-water RMS is −59.2 dBFS and air is −59.6 dBFS. The score measures
−52.4 and −52.8 dBFS RMS per channel at default levels. Its 144,000-frame
overlap joins sustained harmonies between attacks. See the
[playback guide](../../docs/GAME.md#listening-in-a-place) for the room fades.

## Other recordings

The elevator additions are original Places audio under MIT, rendered offline as a short traction-motor/cable shaft pass and a restrained
arrival ding. They are committed mono 44.1 kHz PCM16 WAVs, preloaded with the
ordinary library. The recipes and output hashes are in the manifests.

`ambience_intercom` adds “The intercom of nothingness” by GrimmReaperSounds
(CC0, source page checked November 5, 2026). It uses the user-supplied MP3,
not a replacement download. The 10–40 s selection is downmixed to mono,
resampled to 44.1 kHz and crossfaded by 0.5 s into a 29.5 s loop. Its
catalog gain is 0.03. It is an optional non-positional ambient cue available
to map authors and the editor sound picker. The Quiet Collection’s Office uses
it on the middle/basement floors, separately from its retained upper-floor HVAC bed.
See the audio guide for an emitter example and the source hash/recipe.

`threshold_air`, `pale_signal` and `below_the_landing` are three original MIT
16-second single-pitch ambient choices, with explicit mono PCM16 16 kHz runtime
formats. Their exact 48 kHz
PCM24 masters and the unchanged 44.1 kHz Empty Room original are preserved under
`assets/references/audio/tonal_ambient/`, outside runtime exports. Empty Room's
narrow-band runtime copy is 16 kHz. The shipped library audit verifies
per-file formats and hashes and enforces the sample budget.
