//! `tonestrand --mcp`: a Model Context Protocol server on standard input and output, so an assistant such as Claude
//! (Claude Desktop, Claude Code) can look effects up, read presets and build new ones.
//!
//! It never talks to a pedal. New and edited presets are written as new `.hlx` files in the library's `Claude` folder;
//! the person opens them in ToneStrand, listens, and sends them to the pedal themselves.
//!
//! The protocol is JSON-RPC 2.0, one message per line. Only what a tools server needs is answered: `initialize`,
//! `ping`, `tools/list` and `tools/call`; notifications get no answer. Nothing else may be printed on standard output.

mod pedal;
#[cfg(test)]
mod tests;
mod tools;

use std::io::{BufRead, Write};
use std::path::PathBuf;

use serde_json::{json, Value};

#[cfg(test)]
pub(crate) use pedal::hex;
pub(crate) use tools::{norm, raw_value};
pub use tools::{Tools, FOLDER};

/// Where a running ToneStrand window says how to reach it (port and token), while assistants may use the pedal.
pub fn bridge_file() -> Option<PathBuf> {
    Some(dirs::config_dir()?.join("ToneStrand").join("assistant-bridge.json"))
}

/// Protocol versions this server speaks; it answers with the client's when it is one of these.
const VERSIONS: [&str; 3] = ["2025-06-18", "2025-03-26", "2024-11-05"];

const INSTRUCTIONS: &str = "\
ToneStrand builds presets for Line 6 Helix-family units (HX Stomp, HX Stomp XL, HX Effects, Helix Floor/LT/Rack).

How to make a tone:
1. Find effects with search_effects: by the gear it models (\"Tube Screamer\", \"Deluxe Reverb\"), by a player in its notes \
(\"Vaughan\"), by kind (category \"Delay\"). Use the ids it returns.
2. Read effect_details for each effect before setting knobs: it gives every knob's name, range and choices.
3. create_preset with the unit, a name (16 characters show on the pedal) and the blocks in signal order. An amp gets its \
matching cab unless you name another (\"cab\") or \"none\"; the matching cab is HX Edit's default pairing, which is not \
always the real amp's speakers (a Super Reverb is a 4x10 combo), so choose the cab yourself when it matters. Knob values are written as HX Edit shows them: 4.5 on a 0-10 \
knob, \"350 ms\", \"-3.0 dB\", \"30%\", or a choice's name.
4. Snapshots (optional) start as copies of the blocks as given and list only what differs: blocks turned on or off and \
knob values.

Presets are saved as new .hlx files in the ToneStrand library's \"Claude\" folder; no file is ever replaced. edit_preset \
also saves a new file. A tone made this way is a starting point to adjust by ear; say so, and ask about their guitar, \
pickups and what they play through when it matters.

The pedal itself (the pedal_ tools) is reached through the ToneStrand window, which must be open, connected, and have \
Settings > Pedal > AI assistants turned on; pedal_status says what is allowed. Everything shows in the window.
- Reading: pedal_presets lists the slots (like 12B); pedal_read gives a slot's preset, or the loaded one with no slot.
- Playing: pedal_load loads a slot. pedal_set, pedal_block and pedal_snapshot change the LOADED preset in the pedal's edit \
buffer only: the person hears it at once and nothing is stored. Blocks are named by path and position, as pedal_read \
shows them. A knob not on snapshots has one value for every snapshot: to change it in the current snapshot alone, \
pass per_snapshot; on_off_cc puts a block's on/off on a MIDI CC. Whether snapshot changes survive picking another snapshot is the pedal's own Snapshot Edits setting \
(Recall or Discard), which these tools can't read: save before switching, or ask. pedal_set also sets a block's \
footswitch and puts a knob on an expression pedal, footswitch or MIDI CC with its range; pedal_read lists what each \
controller moves. pedal_try puts a preset file on the pedal to hear (edit buffer only).
- To rework a pedal preset as a file: pedal_copy_to_library, then edit_preset, then pedal_try.
- Storing (pedal_save, pedal_write, pedal_rename, pedal_slots) needs its own setting; ToneStrand backs each slot up first and \
usually asks the person to confirm in its window. Only store when the person asked for it, and say which slot.";

/// The tools and their input schemas.
fn tool_list() -> Value {
    let knobs = json!({
        "type": "object",
        "description": "Knob name (or id) to value, as HX Edit shows it: {\"Drive\": 4.5, \"Mix\": \"30%\", \"Time\": \"380 ms\"}",
        "additionalProperties": { "type": ["number", "string", "boolean"] }
    });
    let block = json!({
        "type": "object",
        "properties": {
            "effect": { "type": "string", "description": "The effect's id from search_effects (or its exact name)" },
            "stereo": { "type": "boolean", "description": "Use the stereo version (default mono)" },
            "on": { "type": "boolean", "description": "On or bypassed (default on)" },
            "knobs": knobs,
            "cab": { "type": "string", "description": "Amps only: a cab id, or \"none\". Default: the amp's matching cab" },
            "cab_knobs": knobs,
            "footswitch": { "type": "integer", "description": "Put its on/off on this footswitch (stomp mode), from 1" },
            "momentary": { "type": "boolean" },
            "label": { "type": "string", "description": "Footswitch label" },
            "ref": { "type": "string", "description": "A name snapshots use to refer to this block (default: the effect as written)" }
        },
        "required": ["effect"]
    });
    let slot = json!({ "type": "string", "description": "A slot label like 12B (pedal_presets lists them)" });
    let setlist = json!({ "type": "integer", "description": "Setlist number as pedal_status lists it (default: the one shown)" });
    let path = json!({ "type": "integer", "description": "Path as pedal_read shows it (default 1)" });
    let position = json!({ "type": "integer", "description": "Position as pedal_read shows it, from 1" });
    let file = json!({ "type": "string", "description": "A preset file: path from list_presets, or a full path" });
    let controller = json!({
        "type": "object",
        "description": "Put one knob on a controller (expression pedal, footswitch or MIDI CC) with its range, or take it off",
        "properties": {
            "knob": { "type": "string" },
            "source": { "type": "string", "description": "EXP 1, EXP 2, FS 3, MIDI CC 11, or none" },
            "from": { "type": ["number", "string"], "description": "The knob's value at the heel / off end, as HX Edit shows it" },
            "to": { "type": ["number", "string"], "description": "The value at the toe / on end" },
            "cab": { "type": "boolean", "description": "Pedal presets: the block's cab's knob" }
        },
        "required": ["knob", "source"]
    });
    let files = json!([
        {
            "name": "search_effects",
            "description": "Find effects (amps, cabs, drives, delays, reverbs, modulation...) by words found in their name, the gear they model, their description or notable players. Every word must match. Returns ids for the other tools.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Words to look for, e.g. \"tube screamer\", \"deluxe\", \"tape echo\". Empty lists everything in the category" },
                    "category": { "type": "string", "description": "Amp, Preamp, Cab, Distortion, Dynamics, EQ, Modulation, Delay, Reverb, Pitch/Synth, Filter, Wah, Volume/Pan, IR, Looper, Send/Return" },
                    "unit": { "type": "string", "description": "Only effects this unit runs" },
                    "limit": { "type": "integer", "description": "Most results to return (default 40)" }
                }
            },
            "annotations": { "readOnlyHint": true }
        },
        {
            "name": "effect_details",
            "description": "One effect's knobs (names, ranges, choices, defaults as HX Edit shows them), what it is based on, its description, DSP cost and matching cab.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "effect": { "type": "string", "description": "Id from search_effects, or the exact name" },
                    "stereo": { "type": "boolean" }
                },
                "required": ["effect"]
            },
            "annotations": { "readOnlyHint": true }
        },
        {
            "name": "list_presets",
            "description": "Preset files (.hlx and pedal backups .hxpreset) in the ToneStrand library, by path relative to it.",
            "inputSchema": {
                "type": "object",
                "properties": { "query": { "type": "string", "description": "Words the file's path must contain" } }
            },
            "annotations": { "readOnlyHint": true }
        },
        {
            "name": "read_preset",
            "description": "What a preset holds: its unit, tempo, each path's blocks with their knob values, footswitches, controllers (which knob an expression pedal, footswitch or MIDI CC moves, and over what range), and each snapshot's differences.",
            "inputSchema": {
                "type": "object",
                "properties": { "file": { "type": "string", "description": "Path from list_presets (relative to the library) or a full path" } },
                "required": ["file"]
            },
            "annotations": { "readOnlyHint": true }
        },
        {
            "name": "create_preset",
            "description": "Build a new preset and save it as a new .hlx file in the library's Claude folder. Refuses a preset that would not fit the unit (blocks, DSP, one Poly effect per path).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "unit": { "type": "string", "description": "HX Stomp, HX Stomp XL, HX Effects, Helix Floor, Helix LT or Helix Rack" },
                    "name": { "type": "string" },
                    "tempo": { "type": "number", "description": "BPM (delays set to follow tempo use it)" },
                    "paths": {
                        "type": "array",
                        "description": "Path 1, and path 2 on a Helix: each a list of blocks in signal order",
                        "items": { "type": "array", "items": block }
                    },
                    "snapshots": {
                        "type": "array",
                        "description": "Optional, in order (snapshot 1 first). Each starts as the blocks given above",
                        "items": {
                            "type": "object",
                            "properties": {
                                "name": { "type": "string", "description": "Up to 10 characters show on the pedal" },
                                "changes": {
                                    "type": "array",
                                    "items": {
                                        "type": "object",
                                        "properties": {
                                            "block": { "type": ["string", "integer"], "description": "A block's ref (or effect as written), or its number in the path from 1" },
                                            "path": { "type": "integer", "description": "With a numbered block (default 1)" },
                                            "on": { "type": "boolean" },
                                            "knobs": knobs,
                                            "cab_knobs": knobs
                                        },
                                        "required": ["block"]
                                    }
                                }
                            }
                        }
                    }
                },
                "required": ["unit", "name", "paths"]
            },
            "annotations": { "destructiveHint": false, "idempotentHint": false }
        },
        {
            "name": "edit_preset",
            "description": "Change a preset and save the result as a NEW .hlx file in the library's Claude folder (the original is never changed). Blocks are named by path and number, as read_preset shows them. Ops: set (on, knobs, cab_knobs, footswitch; with \"snapshot\" only in that snapshot), add (a block, at the end or before block \"at\"), remove, replace (another effect in that block's place), snapshot_name, tempo.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "file": { "type": "string", "description": "Path from list_presets or a full path; .hlx or .hxpreset" },
                    "name": { "type": "string", "description": "A new name (default: the same)" },
                    "changes": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "op": { "type": "string", "enum": ["set", "add", "remove", "replace", "snapshot_name", "tempo"] },
                                "path": { "type": "integer", "description": "Default 1" },
                                "block": { "type": "integer", "description": "The block's number in the path, from 1 (set, remove, replace)" },
                                "at": { "type": "integer", "description": "add: before this block (default: at the end)" },
                                "snapshot": { "type": ["integer", "string"], "description": "set: only in this snapshot (number from 1, or name); snapshot_name: its number" },
                                "effect": { "type": "string", "description": "add, replace" },
                                "stereo": { "type": "boolean" },
                                "on": { "type": "boolean" },
                                "knobs": knobs,
                                "cab": { "type": "string" },
                                "cab_knobs": knobs,
                                "footswitch": { "type": "integer", "description": "0 takes it off" },
                                "momentary": { "type": "boolean" },
                                "controller": controller.clone(),
                                "name": { "type": "string", "description": "snapshot_name" },
                                "bpm": { "type": "number", "description": "tempo" }
                            },
                            "required": ["op"]
                        }
                    }
                },
                "required": ["file", "changes"]
            },
            "annotations": { "destructiveHint": false, "idempotentHint": false }
        }
    ]);
    let pedal = json!([
        {
            "name": "pedal_status",
            "description": "The pedal as the open ToneStrand window sees it: connected or not, unit, setlists, the loaded preset, and what assistants are allowed to do.",
            "inputSchema": { "type": "object", "properties": {} },
            "annotations": { "readOnlyHint": true }
        },
        {
            "name": "pedal_presets",
            "description": "The presets stored on the pedal: each slot's label (like 12B) and name, and which one is loaded.",
            "inputSchema": { "type": "object", "properties": { "setlist": setlist } },
            "annotations": { "readOnlyHint": true }
        },
        {
            "name": "pedal_read",
            "description": "A preset on the pedal: a slot's, or with no slot the loaded one as it plays now (with unsaved changes). Blocks with their path and position, knob values as HX Edit shows them, the cab, footswitches, controllers (which knob or on/off an expression pedal, footswitch or MIDI CC moves, and over what range; an expression pedal on MIDI shows as its CC), snapshots and which blocks each turns off, and the free positions.",
            "inputSchema": { "type": "object", "properties": { "slot": slot.clone(), "setlist": setlist } },
            "annotations": { "readOnlyHint": true }
        },
        {
            "name": "pedal_copy_to_library",
            "description": "Save a pedal preset (a slot, or the loaded one) as a new .hlx in the library's Claude folder, to change with edit_preset and hear with pedal_try.",
            "inputSchema": { "type": "object", "properties": { "slot": slot.clone(), "setlist": setlist, "name": { "type": "string" } } },
            "annotations": { "destructiveHint": false }
        },
        {
            "name": "pedal_load",
            "description": "Load a slot's preset on the pedal (what the person hears changes). Unsaved changes to the preset loaded before are dropped by the pedal: when changes made with these tools are not saved, it refuses unless discard_changes is true (ask the person first, or pedal_save).",
            "inputSchema": { "type": "object", "properties": { "slot": slot.clone(), "setlist": setlist, "discard_changes": { "type": "boolean" } }, "required": ["slot"] },
            "annotations": { "destructiveHint": false }
        },
        {
            "name": "pedal_set",
            "description": "Change a block of the LOADED preset now (edit buffer only; nothing stored): on/off, knobs, its cab's knobs, the footswitch that turns it on and off, and a knob's controller (expression pedal, footswitch or MIDI CC, with its range). With per_snapshot, knobs not yet on snapshots are put on them first, so the change belongs to the current snapshot alone. The pedal's global Snapshot Edits setting decides what happens to snapshot changes when another snapshot is picked: with \"Discard\" they are lost, so pedal_save before switching snapshots (or tell the person).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": path,
                    "position": position.clone(),
                    "on": { "type": "boolean" },
                    "knobs": knobs,
                    "cab_knobs": knobs,
                    "per_snapshot": { "type": "boolean", "description": "Only the current snapshot gets the new knob values" },
                    "footswitch": { "type": "integer", "description": "The footswitch that turns this block on and off, from 1 (0 takes it off)" },
                    "on_off_cc": { "type": ["integer", "string"], "description": "A MIDI CC (0 to 127) that turns this block on and off, or \"none\"" },
                    "controller": controller
                },
                "required": ["position"]
            },
            "annotations": { "destructiveHint": false }
        },
        {
            "name": "pedal_block",
            "description": "Put an effect into a free position of the loaded preset (add), change the effect in a position (replace), or take it out (remove). Edit buffer only; the pedal may refuse when DSP runs out.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "op": { "type": "string", "enum": ["add", "replace", "remove"] },
                    "path": path,
                    "position": position,
                    "effect": { "type": "string", "description": "add, replace: id from search_effects" },
                    "stereo": { "type": "boolean" },
                    "cab": { "type": "string", "description": "Amps: a cab id or \"none\" (default: its matching cab)" }
                },
                "required": ["op", "position"]
            },
            "annotations": { "destructiveHint": false }
        },
        {
            "name": "pedal_snapshot",
            "description": "Switch the loaded preset to a snapshot, or with \"name\" rename it (edit buffer only).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "snapshot": { "type": ["integer", "string"], "description": "Number from 1, or its name" },
                    "name": { "type": "string", "description": "New name (up to 10 characters)" }
                },
                "required": ["snapshot"]
            },
            "annotations": { "destructiveHint": false }
        },
        {
            "name": "pedal_try",
            "description": "Put a preset file (.hlx, converted with the loaded preset as template, or .hxpreset) on the pedal to hear it now, in place of the loaded preset's sound. Edit buffer only: nothing is stored; loading another preset drops it.",
            "inputSchema": { "type": "object", "properties": { "file": file.clone(), "discard_changes": { "type": "boolean", "description": "Needed when changes made with these tools to the loaded preset are not saved" } }, "required": ["file"] },
            "annotations": { "destructiveHint": false }
        },
        {
            "name": "pedal_save",
            "description": "STORE the loaded preset, with its changes, in its own slot (backed up first; the person usually confirms in ToneStrand).",
            "inputSchema": { "type": "object", "properties": { "name": { "type": "string", "description": "Default: its current name" } } },
            "annotations": { "destructiveHint": true }
        },
        {
            "name": "pedal_write",
            "description": "STORE a preset file in a slot, replacing what is there (backed up first; the person usually confirms in ToneStrand). A .hlx is converted with the loaded preset as template.",
            "inputSchema": {
                "type": "object",
                "properties": { "file": file, "slot": slot.clone(), "setlist": setlist, "name": { "type": "string" } },
                "required": ["file", "slot"]
            },
            "annotations": { "destructiveHint": true }
        },
        {
            "name": "pedal_rename",
            "description": "Rename a preset slot on the pedal (the person usually confirms in ToneStrand).",
            "inputSchema": { "type": "object", "properties": { "slot": slot.clone(), "setlist": setlist, "name": { "type": "string" } }, "required": ["slot", "name"] },
            "annotations": { "destructiveHint": true }
        },
        {
            "name": "pedal_slots",
            "description": "Copy, move or swap preset slots on the pedal (each slot that changes is backed up first; the person usually confirms).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "op": { "type": "string", "enum": ["copy", "move", "swap"] },
                    "from": slot.clone(),
                    "to": slot,
                    "setlist": setlist
                },
                "required": ["op", "from", "to"]
            },
            "annotations": { "destructiveHint": true }
        }
    ]);
    let mut all = files.as_array().cloned().unwrap_or_default();
    all.extend(pedal.as_array().cloned().unwrap_or_default());
    Value::Array(all)
}

impl Tools {
    fn call(&self, name: &str, args: &Value) -> tools::Reply {
        match name {
            "search_effects" => self.search_effects(args),
            "effect_details" => self.effect_details(args),
            "list_presets" => self.list_presets(args),
            "read_preset" => self.read_preset(args),
            "create_preset" => self.create_preset(args),
            "edit_preset" => self.edit_preset(args),
            "pedal_status" => self.pedal_status(args),
            "pedal_presets" => self.pedal_presets(args),
            "pedal_read" => self.pedal_read(args),
            "pedal_copy_to_library" => self.pedal_copy_to_library(args),
            "pedal_load" => self.pedal_load(args),
            "pedal_set" => self.pedal_set(args),
            "pedal_snapshot" => self.pedal_snapshot(args),
            "pedal_block" => self.pedal_block(args),
            "pedal_try" => self.pedal_try(args),
            "pedal_save" => self.pedal_save(args),
            "pedal_write" => self.pedal_write(args),
            "pedal_rename" => self.pedal_rename(args),
            "pedal_slots" => self.pedal_slots(args),
            other => Err(format!("no tool called {other}")),
        }
    }

    /// The answer to one message, or None for a notification.
    pub fn handle(&self, msg: &Value) -> Option<Value> {
        let id = msg.get("id").cloned()?;
        let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
        let params = msg.get("params").cloned().unwrap_or(Value::Null);
        let result = match method {
            "initialize" => {
                let asked = params.get("protocolVersion").and_then(Value::as_str).unwrap_or("");
                let version = VERSIONS.iter().find(|v| **v == asked).copied().unwrap_or(VERSIONS[0]);
                Ok(json!({
                    "protocolVersion": version,
                    "capabilities": { "tools": {} },
                    "serverInfo": { "name": "tonestrand", "title": "ToneStrand", "version": env!("CARGO_PKG_VERSION") },
                    "instructions": INSTRUCTIONS,
                }))
            }
            "ping" => Ok(json!({})),
            "tools/list" => Ok(json!({ "tools": tool_list() })),
            "tools/call" => {
                let name = params.get("name").and_then(Value::as_str).unwrap_or("");
                let args = params.get("arguments").cloned().unwrap_or_else(|| json!({}));
                // A tool's own failure is a result the assistant reads and can act on, not a protocol error.
                let (text, is_error) = match self.call(name, &args) {
                    Ok(v) => (serde_json::to_string_pretty(&v).unwrap_or_default(), false),
                    Err(e) => (e, true),
                };
                Ok(json!({ "content": [{ "type": "text", "text": text }], "isError": is_error }))
            }
            _ => Err((-32601, format!("method not found: {method}"))),
        };
        Some(match result {
            Ok(r) => json!({ "jsonrpc": "2.0", "id": id, "result": r }),
            Err((code, message)) => json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } }),
        })
    }
}

/// The preset library folder, as the window uses it (`TONESTRAND_LIBRARY` first, as in the window).
fn library_dir(settings: &crate::boxes::Settings) -> PathBuf {
    std::env::var_os("TONESTRAND_LIBRARY")
        .map(PathBuf::from)
        .or_else(|| settings.library.as_ref().map(PathBuf::from))
        .unwrap_or_else(|| dirs::document_dir().unwrap_or_else(|| PathBuf::from(".")).join("ToneStrand Presets"))
}

/// Serve until standard input closes.
pub fn serve() {
    let settings = crate::boxes::Settings::load();
    // Messages about the effects list go to standard error, which the client keeps as a log.
    let Some(cat) = crate::catalog::load_best(settings.hx_edit.as_deref()) else {
        eprintln!("ToneStrand MCP: no effects list found");
        std::process::exit(1);
    };
    let tools = Tools { cat, library: library_dir(&settings) };
    eprintln!("ToneStrand MCP: library {}", tools.library.display());
    let stdin = std::io::stdin();
    let mut out = std::io::stdout().lock();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        let reply = match serde_json::from_str::<Value>(&line) {
            Ok(Value::Array(batch)) => {
                let answers: Vec<Value> = batch.iter().filter_map(|m| tools.handle(m)).collect();
                (!answers.is_empty()).then(|| Value::Array(answers))
            }
            Ok(msg) => tools.handle(&msg),
            Err(e) => {
                Some(json!({ "jsonrpc": "2.0", "id": Value::Null, "error": { "code": -32700, "message": format!("parse error: {e}") } }))
            }
        };
        if let Some(r) = reply {
            if writeln!(out, "{r}").and_then(|_| out.flush()).is_err() {
                break;
            }
        }
    }
}
