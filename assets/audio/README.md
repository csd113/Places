# Places sound library

The runtime reads `catalog.json` and the committed PCM WAVs in this directory.
There is no asset generation or download during startup, level loading, or normal
compilation.

Imported source recordings are **CC0-1.0**, verified against the authors' linked
primary pages on October 16, 2026, with the intercom addition checked November 5, 2026.
Original Places ambience, elevator and interaction sounds use the repository
MIT license. Credit Kenney, rubberduck, TinyWorlds, Peludo, Longor, isaiah658,
csaszi and GrimmReaperSounds. Peludo's requested project reference is
<https://rnan.itch.io/>. Retain this directory's provenance and license records
when distributing the library with Places.

- `catalog.json` lists cue IDs, relative WAV paths, gains, looping and spatial
  defaults, and the maximum measured RMS amplitude across each cue's takes.
- `provenance.json` credits each source and pins source and output SHA-256
  hashes. Imported packs also include URLs and archive member names.
- `authoring.json` records source selections, trims, layers and level targets.
- `licenses/` contains original Kenney notices and complete source credits.

See [the audio asset guide](https://github.com/csd113/Places/blob/29e12d9aa52b6c54f1d5d2d46cf8a524cf5862f7/docs/assets/AUDIO.md) for historical cue purposes, examples and measurements. Its old import
commands are no longer maintained.

From the checkout, `python3 assets/inspection/audio.py --check` verifies the
committed WAVs, provenance and authored cue references. It reports the current
file count, bank size and decoded memory budget without generating files.

## Player interactions

The `places_interaction_foley_015` record identifies original hand, prop and
mechanism sounds by Places contributors under MIT. Each `layers` entry gives
the source stem, start and end in milliseconds, playback speed, relative dB
and offset in milliseconds. The source table pins the 48 kHz stereo takes.
The authoring records specify frequency limits in Hz, a presence adjustment
in dB near 3.65 kHz and `level_dbfs` targets for the loudest 60 ms RMS and
peak after cue gain. Cuts, fades, filtering and gain control are offline.
Only the finished mono PCM16 WAVs play in the game.

| Action | Sound and trigger |
| --- | --- |
| Pick up or activate a prop | `prop_plastic`, `prop_ceramic`, `prop_bell` or the prop's own cue on pickup. `prop_bowling` pairs a low, solid contact with a fingertip tap on the ball. `hand_grip` covers otherwise silent pickups and a lighter activation touch. |
| Set down, throw or pass | `hand_release` follows a successful drop, a handoff to a character or a safe release before a crowbar swing. `hand_throw` follows a successful throw. Physics supplies the later surface contact, including quiet drops, bowling and bottle breakage. |
| Strike or repair | `impact_hard`, `impact_wood`, `impact_metal`, `impact_glass`, `impact_soft` or `prop_glass_shatter` according to the existing impact route. A seated board uses wood. |
| Doors, switches and buttons | `door_open` and `door_close` follow hinged motion. `switch_click` covers lighting, script-only wall switches, reward buttons, levers and lift controls. Cabinet doors and small moving hatches use `panel_latch`. Sliding leaves use `door_slide` and floor buttons use a low plate tap on motion or reversal. |
| Elevator | `elevator_travel` follows the ride and `elevator_arrive` marks arrival. The separate `elevator_shaft` sound retains its original source. |
| Hand tools | `flashlight_click` on toggle and `tool_handle` on equip or stow. The crowbar uses a quiet `hand_throw` sweep at the strike instant, then `crowbar_contact` for rigid hits or `impact_soft` for bodies. |
| Pistol | The existing `pistol_*` pickup, fire, empty, magazine out/in, slide, impact and casing events retain their timing. Fire, impact and casing alternate takes. |
| Wind and shake | `christmas_music_box_wind` retains the wind interval. The soft and firm `christmas_sleigh_jingle_*` takes follow the existing motion thresholds. The tune is separate. |

A compound door's rig validation identifies its largest moving face and whether
it pivots. Only an accepted change in direction starts a cue. Fixed scenery
such as the decorative maintenance hatch has no motion event.

The shared game and editor handling cues use
`PerceptionOwner::Presentation` so new feedback adds no AI stimulus.
Remastered cues retain their authored gains and ranges. Their optional
`hearing_rms` preserves the masking reference when a map loops a cue.
The audit checks the actual WAV RMS independently of that reference.

## Ambient sources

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
formats. Their 48 kHz PCM24 masters and the 44.1 kHz Empty Room original are
preserved under `assets/references/audio/tonal_ambient/`, outside runtime
exports. Empty Room uses a reversible 16 kHz narrow-band runtime copy. The
bank audit verifies per-file formats and hashes and enforces the decoded
memory budget.
