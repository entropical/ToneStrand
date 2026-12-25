# Making presets with an AI assistant (MCP)

`tonestrand --mcp` is a [Model Context Protocol](https://modelcontextprotocol.io) server. An assistant that speaks MCP
(Claude Code, Claude Desktop, others) starts it and can then look up effects, read your presets and build new ones,
so you can ask for "a preset similar to Stevie Ray Vaughan, but with more delay".

Two kinds of tools:

- **Files** (always available): new and edited presets are saved as new `.hlx` files in the library's `Claude` folder
  (the "Claude" setlist on the Library page); no existing file is replaced.
- **The pedal** (`pedal_` tools, off until you turn them on): through the open ToneStrand window, which must be connected.
  The window does the work as your clicks would, so you see everything it does, and the pedal rules hold: every slot is
  backed up before it is written, documents go through `encode_checked`, writes are paced.

## Setting it up

Claude Code (all projects):

    claude mcp add -s user tonestrand -- /Applications/ToneStrand.app/Contents/MacOS/tonestrand --mcp

Use the path of your ToneStrand program (`tonestrand.exe` on Windows, `/usr/bin/tonestrand` from the .deb). For Claude
Desktop, add the same command to `claude_desktop_config.json` under `mcpServers`:

    "tonestrand": { "command": "/Applications/ToneStrand.app/Contents/MacOS/tonestrand", "args": ["--mcp"] }

It uses the library folder and HX Edit folder from ToneStrand's settings (`TONESTRAND_LIBRARY` overrides the library,
as for the window). The effects list is HX Edit's when installed, else the built-in one.

## Tools

| Tool | Does |
|---|---|
| `search_effects` | Finds effects by words in their name, the gear they model, their description or notable players; by category and unit |
| `effect_details` | One effect's knobs (names, ranges, choices, defaults as HX Edit shows them), description, DSP cost, matching cab |
| `list_presets` | `.hlx` and `.hxpreset` files in the library |
| `read_preset` | A preset's blocks and knob values, footswitches, and what each snapshot changes (`.hxpreset` is converted first) |
| `create_preset` | Builds a preset: one or two paths of blocks, knob values, an amp's cab, footswitches, snapshots |
| `edit_preset` | Changes a preset (set, add, remove, replace blocks; one snapshot's values; snapshot names; tempo) and saves a **new** file |

Knob values go in and come out as HX Edit shows them (`4.5`, `"350 ms"`, `"-3.0 dB"`, `"30%"`, a choice's name). A
knob with a fixed set of choices only takes one of their names. Snapshot changes are made the way the editor makes
them (select the snapshot, turn the knob), so the knob comes under snapshot control.

Before saving, a preset is checked against the unit: blocks per path, effects the unit runs (HX Effects has no amps),
the DSP estimate (refused over 100%, a note from 95%), one Poly effect per path; names longer than the pedal shows get a
note. A refused request writes nothing.

## The pedal (live)

Settings > Pedal > **AI assistants**:

- **Let assistants read the pedal and change the loaded preset**: `pedal_status`, `pedal_presets`, `pedal_read`,
  `pedal_copy_to_library`, `pedal_load`, `pedal_set` (on/off, knobs, cab knobs, the block's footswitch, its on/off on a
  MIDI CC (`on_off_cc`: the pedal has no request of its own for that, so the edit buffer is rewritten with the pedal's own
  record), and a knob's controller: an expression pedal, footswitch or MIDI CC with its range; `per_snapshot` puts a knob on snapshots
  first, as the Focus pad does, so the change belongs to the current snapshot alone), `pedal_block` (add, replace,
  remove an effect), `pedal_snapshot` (switch, rename) and `pedal_try` (put a preset file in the edit buffer to hear it).
  None of these stores anything: they change the pedal's edit buffer, which the next preset change drops. So once the
  assistant has changed the loaded preset, `pedal_load` and `pedal_try` refuse unless it passes `discard_changes`
  (or saves first). Whether snapshot changes survive picking another snapshot is the pedal's own Snapshot Edits
  setting (Recall or Discard), which the tools can't read. Reading a preset lists its controllers: what each expression
  pedal, footswitch and MIDI CC moves, and over what range.
- **...and store presets in its slots**: `pedal_save` (the loaded preset into its slot), `pedal_write` (a file into a
  slot), `pedal_rename`, `pedal_slots` (copy, move, swap). Each slot is backed up first, and with "Ask before writing to
  or clearing a slot" on (General, on by default) ToneStrand asks you in its window and the assistant waits for your answer.

How it works: while the first setting is on, the window listens on `127.0.0.1` (a free port) and writes the port and a
random token to `assistant-bridge.json` next to `settings.json` (readable by your user only; removed when the window
closes or the setting is turned off). `tonestrand --mcp` reads that file and sends one JSON request per connection. The
window handles it on its own thread, sends the pedal commands, then `Cmd::Marker`: the pedal thread runs commands in
order, so the marker's answer means the request is done, and the errors before it are its errors. Code:
`src/window/assistant.rs` (the window's side), `src/mcp/pedal.rs` (the tools).

## Limits

- The pedal tools were checked against a pretend pedal (tests), the window and real presets read from backups; on a real
  pedal: reading, loading and live knob changes. Not tried there yet: footswitch and controller assignment, `on_off_cc`.
- `edit_preset` puts knobs on controllers in a .hlx; a block's on/off on a MIDI CC in a .hlx is not supported (its form
  in HX Edit's files is not known here).
- Serial paths only: `create_preset` doesn't make splits, and `edit_preset` adds into a split path only at its end.
- An amp's matching cab is HX Edit's default pairing, not always the real amp's speakers; the assistant is told to choose.
- A tone made this way is a starting point; its knob values come from the assistant's knowledge of the gear.

## Code

`src/mcp/mod.rs` (JSON-RPC over standard input and output, the tool list and their schemas, the instructions sent at
`initialize`), `src/mcp/tools.rs` (the tools, over `core/src/hlx/`, `snapshots.rs`, the catalog and `files.rs`),
`src/mcp/tests.rs`. Nothing but protocol messages may be printed on standard output; logs go to standard error.
