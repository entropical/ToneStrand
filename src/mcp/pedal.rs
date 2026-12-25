//! The MCP tools that use the pedal through a running ToneStrand window (its assistant bridge, `window/assistant.rs`).
//! The window does the work as a click would, so it shows everything, keeps the pedal's rules and asks before storing.

use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::Duration;

use serde_json::{json, Value};

use super::tools::{Reply, Tools};
use crate::hlx;

const NOT_OPEN: &str = "ToneStrand is not open with assistant access turned on. Ask the person to open ToneStrand, connect \
the pedal, and turn on Settings > Pedal > AI assistants.";

/// A pedal document as hex text (how a `.hxpreset` travels to the window).
pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// One request to the window: its answer, or why there is none.
fn ask(op: &str, args: Value) -> Reply {
    let file = super::bridge_file().ok_or(NOT_OPEN)?;
    let info: Value = std::fs::read_to_string(&file).ok().and_then(|t| serde_json::from_str(&t).ok()).ok_or(NOT_OPEN)?;
    let port = info.get("port").and_then(Value::as_u64).and_then(|p| u16::try_from(p).ok()).ok_or(NOT_OPEN)?;
    let token = info.get("token").and_then(Value::as_str).ok_or(NOT_OPEN)?;
    let mut s = TcpStream::connect_timeout(&SocketAddr::from(([127, 0, 0, 1], port)), Duration::from_secs(2)).map_err(|_| NOT_OPEN)?;
    let _ = s.set_read_timeout(Some(Duration::from_secs(200)));
    writeln!(s, "{}", json!({ "token": token, "op": op, "args": args })).map_err(|e| e.to_string())?;
    let mut line = String::new();
    BufReader::new(&s).read_line(&mut line).map_err(|e| format!("no answer from ToneStrand: {e}"))?;
    let v: Value = serde_json::from_str(&line).map_err(|_| "ToneStrand closed the link".to_owned())?;
    if v.get("ok").and_then(Value::as_bool) == Some(true) {
        Ok(v.get("result").cloned().unwrap_or(Value::Null))
    } else {
        Err(v.get("error").and_then(Value::as_str).unwrap_or("ToneStrand said no").to_owned())
    }
}

/// The arguments that are passed on as they are.
fn pick(a: &Value, keys: &[&str]) -> Value {
    let mut out = serde_json::Map::new();
    for k in keys {
        if let Some(v) = a.get(*k) {
            out.insert((*k).to_owned(), v.clone());
        }
    }
    Value::Object(out)
}

impl Tools {
    pub fn pedal_status(&self, _: &Value) -> Reply {
        ask("status", json!({}))
    }

    pub fn pedal_presets(&self, a: &Value) -> Reply {
        ask("presets", pick(a, &["setlist"]))
    }

    pub fn pedal_read(&self, a: &Value) -> Reply {
        ask("read", pick(a, &["setlist", "slot"]))
    }

    /// A slot (or the loaded preset) saved as a .hlx in the Claude folder, to edit with the file tools.
    pub fn pedal_copy_to_library(&self, a: &Value) -> Reply {
        let mut args = pick(a, &["setlist", "slot"]);
        args.as_object_mut().expect("an object").insert("hlx".into(), json!(true));
        let got = ask("read", args)?;
        let mut doc = got.get("hlx").cloned().ok_or("ToneStrand sent no preset")?;
        let name =
            a.get("name").and_then(Value::as_str).or_else(|| got.get("name").and_then(Value::as_str)).unwrap_or("").trim().to_owned();
        if !name.is_empty() {
            hlx::set_name(&mut doc, &name);
        }
        self.save_copy(&doc)
    }

    pub fn pedal_load(&self, a: &Value) -> Reply {
        ask("load", pick(a, &["setlist", "slot", "discard_changes"]))
    }

    pub fn pedal_set(&self, a: &Value) -> Reply {
        ask("set", pick(a, &["path", "position", "on", "knobs", "cab_knobs", "per_snapshot", "footswitch", "controller", "on_off_cc"]))
    }

    pub fn pedal_snapshot(&self, a: &Value) -> Reply {
        ask("snapshot", pick(a, &["snapshot", "name"]))
    }

    pub fn pedal_block(&self, a: &Value) -> Reply {
        let mut args = pick(a, &["op", "path", "position"]);
        let o = args.as_object_mut().expect("an object");
        if let Some(e) = a.get("effect").and_then(Value::as_str) {
            let n = self.find_effect(e, a.get("stereo").and_then(Value::as_bool))?;
            o.insert("effect".into(), json!(self.cat.symbol(n)));
        }
        match a.get("cab").and_then(Value::as_str) {
            Some(c) if c.eq_ignore_ascii_case("none") => {
                o.insert("cab".into(), json!("none"));
            }
            Some(c) => {
                let n = self.find_effect(c, None)?;
                o.insert("cab".into(), json!(self.cat.symbol(n)));
            }
            None => {}
        }
        ask("block", args)
    }

    /// The preset a file holds, as the window takes it: .hlx JSON, or a pedal document in hex.
    fn payload(&self, file: &str) -> Result<serde_json::Map<String, Value>, String> {
        let path = self.resolve_file(file);
        let bytes = std::fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let mut out = serde_json::Map::new();
        if path.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("hxpreset")) {
            crate::devpreset::DevicePreset::parse(&bytes).map_err(|e| format!("{}: {e}", path.display()))?;
            out.insert("doc_hex".into(), json!(hex(&bytes)));
        } else {
            out.insert("preset".into(), hlx::parse_text(&String::from_utf8_lossy(&bytes))?);
        }
        Ok(out)
    }

    pub fn pedal_try(&self, a: &Value) -> Reply {
        let file = a.get("file").and_then(Value::as_str).ok_or("\"file\" is required")?;
        let mut args = self.payload(file)?;
        if let Some(d) = a.get("discard_changes") {
            args.insert("discard_changes".into(), d.clone());
        }
        ask("audition", Value::Object(args))
    }

    pub fn pedal_save(&self, a: &Value) -> Reply {
        ask("save", pick(a, &["name"]))
    }

    pub fn pedal_write(&self, a: &Value) -> Reply {
        let file = a.get("file").and_then(Value::as_str).ok_or("\"file\" is required")?;
        let mut args = self.payload(file)?;
        for k in ["slot", "setlist", "name"] {
            if let Some(v) = a.get(k) {
                args.insert(k.into(), v.clone());
            }
        }
        if args.contains_key("doc_hex") && !args.contains_key("name") {
            let stem = self.resolve_file(file).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
            args.insert("name".into(), json!(stem));
        }
        ask("write", Value::Object(args))
    }

    pub fn pedal_rename(&self, a: &Value) -> Reply {
        ask("rename", pick(a, &["setlist", "slot", "name"]))
    }

    pub fn pedal_slots(&self, a: &Value) -> Reply {
        ask("slots", pick(a, &["setlist", "op", "from", "to"]))
    }
}
