use serde_json::{json, Value};

use super::*;

/// The tools over the built-in effects list and an empty library of their own.
fn tools(tag: &str) -> Tools {
    let (_, pack) = crate::catalog::builtin().expect("a built-in catalog");
    let cat = crate::catalog::Catalog::from_pack(pack).expect("the built-in catalog reads");
    let library = std::env::temp_dir().join(format!("tonestrand-mcp-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&library);
    std::fs::create_dir_all(&library).unwrap();
    Tools { cat, library }
}

fn call(t: &Tools, name: &str, args: Value) -> Result<Value, String> {
    let reply =
        t.handle(&json!({ "jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": { "name": name, "arguments": args } })).unwrap();
    let result = &reply["result"];
    let text = result["content"][0]["text"].as_str().unwrap().to_owned();
    if result["isError"].as_bool().unwrap() {
        Err(text)
    } else {
        Ok(serde_json::from_str(&text).unwrap())
    }
}

/// A Texas-blues preset: a Tube Screamer on a footswitch, a Super Reverb into a 4x10, tape delay, spring; snapshots.
fn texas() -> Value {
    json!({
        "unit": "HX Stomp", "name": "Texas Flood", "tempo": 96,
        "paths": [[
            { "effect": "Scream 808", "ref": "ts", "knobs": { "Gain": 1.5, "Tone": "6.0", "Level": 8.5 }, "footswitch": 1 },
            { "effect": "HD2_AmpUSSuperVib", "cab": "4x10 Tweed P10R", "knobs": { "Drive": 6, "Bright": "On" }, "cab_knobs": { "Distance": 2 } },
            { "effect": "Transistor Tape", "ref": "delay", "knobs": { "Time": "420 ms", "Mix": "28%" } }
        ]],
        "snapshots": [
            { "name": "Rhythm", "changes": [{ "block": "ts", "on": false }, { "block": "delay", "knobs": { "Mix": "15%" } }] },
            { "name": "Lead", "changes": [{ "block": 3, "knobs": { "Mix": "35%" } }] }
        ]
    })
}

#[test]
fn the_protocol_answers_initialize_lists_tools_and_ignores_notifications() {
    let t = tools("protocol");
    let init =
        t.handle(&json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "protocolVersion": "2025-03-26" } })).unwrap();
    assert_eq!(init["result"]["protocolVersion"], "2025-03-26");
    assert!(init["result"]["capabilities"]["tools"].is_object());
    // An unknown version gets the newest one this server speaks.
    let other =
        t.handle(&json!({ "jsonrpc": "2.0", "id": 2, "method": "initialize", "params": { "protocolVersion": "1999-01-01" } })).unwrap();
    assert_eq!(other["result"]["protocolVersion"], VERSIONS[0]);
    assert!(t.handle(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized" })).is_none());
    let list = t.handle(&json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/list" })).unwrap();
    let names: Vec<&str> = list["result"]["tools"].as_array().unwrap().iter().map(|x| x["name"].as_str().unwrap()).collect();
    assert_eq!(&names[..6], ["search_effects", "effect_details", "list_presets", "read_preset", "create_preset", "edit_preset"]);
    assert_eq!(names.iter().filter(|n| n.starts_with("pedal_")).count(), 13);
    // Every tool listed is one `call` knows.
    for n in &names {
        let r = t.handle(&json!({ "jsonrpc": "2.0", "id": 9, "method": "tools/call", "params": { "name": n, "arguments": {} } })).unwrap();
        assert!(!r["result"]["content"][0]["text"].as_str().unwrap().starts_with("no tool called"), "{n}");
    }
    let missing = t.handle(&json!({ "jsonrpc": "2.0", "id": 4, "method": "resources/list" })).unwrap();
    assert_eq!(missing["error"]["code"], -32601);
    // A tool's failure is a result the assistant reads, not a protocol error.
    assert!(call(&t, "no_such_tool", json!({})).is_err());
}

#[test]
fn effects_are_found_by_the_gear_they_model_and_read_in_display_units() {
    let t = tools("search");
    let found = call(&t, "search_effects", json!({ "query": "tube screamer" })).unwrap();
    assert!(found["effects"].as_array().unwrap().iter().any(|e| e["id"] == "HD2_DistScream808Mono"), "{found}");
    let amps = call(&t, "search_effects", json!({ "query": "vaughan", "category": "amp" })).unwrap();
    assert!(amps["effects"].as_array().unwrap().iter().all(|e| e["category"] == "Amp"));
    // HX Effects runs no amps.
    let none = call(&t, "search_effects", json!({ "query": "deluxe", "category": "amp", "unit": "HX Effects" })).unwrap();
    assert_eq!(none["found"], 0);
    let d = call(&t, "effect_details", json!({ "effect": "Transistor Tape" })).unwrap();
    let time = d["knobs"].as_array().unwrap().iter().find(|k| k["name"] == "Time").unwrap();
    assert!(time["max"].as_str().unwrap().ends_with(" s"), "{time}");
}

#[test]
fn a_preset_is_built_with_its_knobs_cab_footswitch_and_snapshots_and_reads_back() {
    let t = tools("create");
    let p = call(&t, "create_preset", texas()).unwrap();
    let saved = std::path::PathBuf::from(p["saved_to"].as_str().unwrap());
    assert_eq!(saved.parent().unwrap(), t.library.join(FOLDER));
    let back = call(&t, "read_preset", json!({ "file": "Claude/Texas Flood.hlx" })).unwrap();
    let blocks = &back["paths"][0]["blocks"];
    assert_eq!(blocks[0]["knobs"]["Gain"], "1.5");
    assert_eq!(blocks[0]["footswitch"], 1);
    assert_eq!(blocks[1]["knobs"]["Bright"], "On");
    assert_eq!(blocks[1]["cab"]["name"], "4x10 Tweed P10R");
    assert_eq!(back["tempo"], 96.0);
    let snaps = back["snapshots"].as_array().unwrap();
    assert_eq!(snaps.len(), 2);
    assert_eq!(snaps[0]["name"], "Rhythm");
    assert_eq!(snaps[0]["blocks_off"], json!(["path 1 #1 Scream 808"]));
    assert_eq!(snaps[0]["knobs"]["path 1 #3 Transistor Tape / Mix"], "15 %");
    assert_eq!(snaps[1]["blocks_off"], json!([]));
    assert_eq!(snaps[1]["knobs"]["path 1 #3 Transistor Tape / Mix"], "35 %");
    // Snapshot 1 is the one selected, so the blocks show its state.
    assert_eq!(blocks[0]["on"], false);
}

#[test]
fn a_preset_never_replaces_a_file() {
    let t = tools("unique");
    let a = call(&t, "create_preset", texas()).unwrap();
    let b = call(&t, "create_preset", texas()).unwrap();
    assert_ne!(a["saved_to"], b["saved_to"]);
    let edited = call(&t, "edit_preset", json!({ "file": a["saved_to"], "changes": [{ "op": "tempo", "bpm": 120 }] })).unwrap();
    assert_ne!(edited["saved_to"], a["saved_to"]);
    let original = call(&t, "read_preset", json!({ "file": a["saved_to"] })).unwrap();
    assert_eq!(original["tempo"], 96.0, "the original is unchanged");
}

#[test]
fn what_would_not_fit_or_is_misspelt_is_refused_with_a_reason() {
    let t = tools("refuse");
    let amp = |n: &str| json!({ "effect": n });
    // Three amps with cabs do not fit one HX Stomp path.
    let heavy =
        json!({ "unit": "HX Stomp", "name": "Too much", "paths": [[amp("US Super Vib"), amp("US Deluxe Nrm"), amp("Tweed Blues Nrm")]] });
    let e = call(&t, "create_preset", heavy).unwrap_err();
    assert!(e.contains("DSP"), "{e}");
    let bad_knob = json!({ "unit": "HX Stomp", "name": "x", "paths": [[{ "effect": "Scream 808", "knobs": { "Fuzz": 3 } }]] });
    assert!(call(&t, "create_preset", bad_knob).unwrap_err().contains("Gain"));
    let bad_value =
        json!({ "unit": "HX Stomp", "name": "x", "paths": [[{ "effect": "Transistor Tape", "knobs": { "Note Sync": "1/5" } }]] });
    assert!(call(&t, "create_preset", bad_value).unwrap_err().contains("1/4"));
    let amp_on_fx = json!({ "unit": "HX Effects", "name": "x", "paths": [[amp("US Deluxe Nrm")]] });
    assert!(call(&t, "create_preset", amp_on_fx).unwrap_err().contains("can't run"));
    let nine = json!({ "unit": "HX Stomp", "name": "x", "paths": [vec![json!({ "effect": "Scream 808" }); 9]] });
    assert!(call(&t, "create_preset", nine).unwrap_err().contains("holds 8"));
    // Nothing was written by any of them.
    assert!(!t.library.join(FOLDER).exists() || std::fs::read_dir(t.library.join(FOLDER)).unwrap().next().is_none());
}

#[test]
fn edits_add_remove_replace_and_change_one_snapshot() {
    let t = tools("edit");
    let p = call(&t, "create_preset", texas()).unwrap();
    let e = call(
        &t,
        "edit_preset",
        json!({
            "file": p["saved_to"], "name": "Texas Flood 2",
            "changes": [
                { "op": "add", "effect": "Deluxe Comp", "at": 1 },
                { "op": "add", "effect": "'63 Spring", "knobs": { "Mix": "20%" } },
                { "op": "replace", "path": 1, "block": 2, "effect": "Valve Driver" },
                { "op": "set", "block": 4, "snapshot": "Lead", "knobs": { "Time": "500 ms" } },
                { "op": "snapshot_name", "snapshot": 3, "name": "Ambient" },
                { "op": "remove", "block": 5 },
                { "op": "add", "effect": "Simple Delay" }
            ]
        }),
    )
    .unwrap();
    let names: Vec<&str> = e["paths"][0]["blocks"].as_array().unwrap().iter().map(|b| b["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["Deluxe Comp", "Valve Driver", "US Super Vib", "Transistor Tape", "Simple Delay"]);
    assert_eq!(e["name"], "Texas Flood 2");
    let snaps = e["snapshots"].as_array().unwrap();
    assert_eq!(snaps.len(), 3);
    assert_eq!(snaps[1]["knobs"]["path 1 #4 Transistor Tape / Time"], "500 ms");
    assert_eq!(snaps[0]["knobs"]["path 1 #4 Transistor Tape / Time"], "420 ms");
}

#[test]
fn a_preset_files_controllers_say_what_each_pedal_moves() {
    let t = tools("controllers");
    let p = call(&t, "create_preset", texas()).unwrap();
    let file = std::path::PathBuf::from(p["saved_to"].as_str().unwrap());
    let mut doc = crate::hlx::parse_text(&std::fs::read_to_string(&file).unwrap()).unwrap();
    let delay = crate::hlx::blocks(&doc).into_iter().find(|b| b.model.contains("TransistorTape")).unwrap();
    crate::snapshots::assign(&mut doc, &delay, "Mix", Some(crate::snapshots::Source::Exp(1)), 0.0, 0.5, None);
    std::fs::write(&file, serde_json::to_vec(&doc).unwrap()).unwrap();
    let back = call(&t, "read_preset", json!({ "file": p["saved_to"] })).unwrap();
    let c = back["controllers"].as_array().unwrap();
    assert_eq!(c.len(), 1, "{back}");
    assert_eq!(c[0]["source"], "EXP 1");
    assert_eq!(c[0]["moves"], "path 1 #3 Transistor Tape / Mix");
    assert_eq!((c[0]["from"].as_str(), c[0]["to"].as_str()), (Some("0 %"), Some("50 %")));
}

#[test]
fn edits_put_knobs_on_controllers_with_their_range_and_take_them_off() {
    let t = tools("edit-controllers");
    let p = call(&t, "create_preset", texas()).unwrap();
    let e = call(
        &t,
        "edit_preset",
        json!({ "file": p["saved_to"], "changes": [
            { "op": "set", "block": 3, "controller": { "knob": "Feedback", "source": "MIDI CC 4", "from": "30%", "to": "80%" } },
            { "op": "set", "block": 1, "controller": { "knob": "Gain", "source": "EXP 1" } }
        ] }),
    )
    .unwrap();
    let c = e["controllers"].as_array().unwrap();
    assert_eq!(c.len(), 2, "{e}");
    let cc = c.iter().find(|x| x["source"] == "MIDI CC 4").unwrap();
    assert_eq!(cc["moves"], "path 1 #3 Transistor Tape / Feedback");
    assert_eq!((cc["from"].as_str(), cc["to"].as_str()), (Some("30 %"), Some("80 %")));
    let exp = c.iter().find(|x| x["source"] == "EXP 1").unwrap();
    assert_eq!((exp["from"].as_str(), exp["to"].as_str()), (Some("0.0"), Some("10.0")), "the knob's whole range when none is given");
    let off = call(
        &t,
        "edit_preset",
        json!({ "file": e["saved_to"], "changes": [{ "op": "set", "block": 1, "controller": { "knob": "Gain", "source": "none" } }] }),
    )
    .unwrap();
    assert_eq!(off["controllers"].as_array().unwrap().len(), 1);
    assert!(call(
        &t,
        "edit_preset",
        json!({ "file": e["saved_to"], "changes": [{ "op": "set", "block": 1, "controller": { "knob": "Gain", "source": "EXP 9" } }] })
    )
    .is_err());
}
