//! What the MCP tools do: look effects up, read presets, and build or edit `.hlx` files.
//!
//! Nothing here talks to a pedal. New and edited presets are always written as new files in the library's
//! `Claude` folder (`files::unique_path`, `files::write_atomic`), so no existing file is ever replaced.

use std::path::{Path, PathBuf};

use serde_json::{json, Map, Value};

use crate::catalog::{self as display, Catalog, Param, DSP_BUDGET};
use crate::hlx::{self, HlxBlock};
use crate::session::{PRESET_NAME_MAX, SNAPSHOT_NAME_MAX};
use crate::{files, realnames, snapshots};

/// The library subfolder the tools write into (shown as a setlist on the Library page).
pub const FOLDER: &str = "Claude";

/// Categories that are routing, not effects: never placed by hand.
const ROUTING: [&str; 4] = ["Input", "Output", "Split", "Merge"];

pub type Reply = Result<Value, String>;

/// Where a block goes: the path's section (`dsp0`), its lane (0 is A), its place, and the block it replaces.
#[derive(Clone, Copy)]
struct Place<'a> {
    dsp: &'a str,
    lane: i64,
    position: i64,
    key: Option<&'a str>,
}

pub struct Tools {
    pub cat: Catalog,
    pub library: PathBuf,
}

/// Lower case with spaces, dashes and underscores taken out, for forgiving name matches.
pub(crate) fn norm(s: &str) -> String {
    s.chars().filter(|c| !matches!(c, ' ' | '-' | '_' | '\'')).flat_map(char::to_lowercase).collect()
}

fn text<'a>(a: &'a Value, key: &str) -> Result<&'a str, String> {
    a.get(key).and_then(Value::as_str).filter(|s| !s.trim().is_empty()).ok_or_else(|| format!("\"{key}\" is required"))
}

/// The unit a preset is for, from its name ("HX Stomp", "helix lt") or its device number.
pub fn unit_of(v: Option<&Value>) -> Result<i64, String> {
    let names = || snapshots::UNITS.iter().map(|u| u.1).collect::<Vec<_>>().join(", ");
    let Some(v) = v else { return Err(format!("\"unit\" is required: one of {}", names())) };
    if let Some(n) = v.as_i64() {
        if snapshots::UNITS.iter().any(|u| u.0 == n) {
            return Ok(n);
        }
    }
    let want = norm(v.as_str().unwrap_or_default());
    let want = match want.as_str() {
        "helix" | "floor" => "helixfloor".to_owned(),
        "lt" => "helixlt".to_owned(),
        "rack" => "helixrack".to_owned(),
        "stomp" => "hxstomp".to_owned(),
        "stompxl" => "hxstompxl".to_owned(),
        "effects" => "hxeffects".to_owned(),
        _ => want,
    };
    snapshots::UNITS.iter().find(|u| norm(u.1) == want).map(|u| u.0).ok_or_else(|| format!("unknown unit {v}: use one of {}", names()))
}

/// What a value from the request means for a knob, as the raw value the file keeps. Numbers and text are read the
/// way HX Edit shows the knob ("4.5", "350 ms", "-3.0 dB", a choice's name); true/false switch an on/off setting.
pub(crate) fn raw_value(meta: Option<&Param>, v: &Value) -> Option<f64> {
    let on_off = meta.is_some_and(|m| m.value_type == 2);
    // A knob with a fixed set of choices takes one of their names exactly: the display parser reads the first number
    // in the text, so "1/5" would otherwise come out as the choice "1/1".
    if let Some(m) = meta.filter(|m| !m.choices.is_empty() && !on_off) {
        let want = match v {
            Value::String(s) => s.trim().to_lowercase(),
            Value::Number(n) => n.to_string(),
            _ => return None,
        };
        let base = m.min.round() as i64;
        return m.choices.iter().position(|c| c.trim().to_lowercase() == want).map(|i| (base + i as i64) as f64);
    }
    match v {
        Value::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
        Value::Number(n) => display::parse_shown(meta, &n.to_string()),
        Value::String(s) => display::parse_shown(meta, s).or_else(|| {
            let s = s.trim().to_lowercase();
            match s.as_str() {
                "on" | "true" | "yes" if on_off => Some(1.0),
                "off" | "false" | "no" if on_off => Some(0.0),
                _ => None,
            }
        }),
        _ => None,
    }
}

/// A raw value in the form the file keeps it (as `hlx::place_model` writes defaults).
fn stored(meta: Option<&Param>, raw: f64) -> Value {
    match meta.map(|m| m.value_type).unwrap_or(1) {
        2 => Value::Bool(raw >= 0.5),
        0 => json!(raw.round() as i64),
        _ => json!(raw),
    }
}

fn as_raw(v: &Value) -> Option<f64> {
    v.as_f64().or_else(|| v.as_bool().map(|b| if b { 1.0 } else { 0.0 }))
}

/// The object at `path` under `/data/tone`, made when missing.
fn tone_obj<'a>(doc: &'a mut Value, path: &[&str]) -> Option<&'a mut Map<String, Value>> {
    let mut v = doc.pointer_mut("/data/tone")?;
    for p in path {
        v = v.as_object_mut()?.entry((*p).to_owned()).or_insert_with(|| json!({}));
    }
    v.as_object_mut()
}

/// Which snapshot a request names: a 1-based number or a snapshot's name.
fn snapshot_index(doc: &Value, v: &Value) -> Result<usize, String> {
    let list = snapshots::list(doc);
    let found = match v {
        Value::Number(n) => n.as_u64().and_then(|n| (n as usize).checked_sub(1)).filter(|i| list.iter().any(|(j, _)| j == i)),
        Value::String(s) => list.iter().find(|(_, name)| norm(name) == norm(s)).map(|(i, _)| *i),
        _ => None,
    };
    found.ok_or_else(|| {
        let have: Vec<String> = list.iter().map(|(i, n)| format!("{} \"{n}\"", i + 1)).collect();
        format!("no snapshot {v}; this preset has {}", have.join(", "))
    })
}

impl Tools {
    // ------------------------------------------------------------ effects ---

    /// The pedal's number for an effect named by its symbol (`HD2_DistScream808Mono`), its `.hlx` id, its name on the
    /// pedal ("Scream 808") or the gear it is based on. Mono unless `stereo`.
    pub fn find_effect(&self, name: &str, stereo: Option<bool>) -> Result<i64, String> {
        let want_stereo = stereo.unwrap_or(false);
        let number = self
            .cat
            .number_of_symbol(name)
            .or_else(|| self.cat.number_for_hlx(name, want_stereo))
            .or_else(|| {
                let want = norm(name);
                let mut hits: Vec<(i64, &str)> = Vec::new();
                for g in &self.cat.groups {
                    for m in &g.models {
                        if norm(&m.name) == want || realnames::real(&m.name).is_some_and(|r| norm(&r) == want) {
                            hits.push((m.number, g.sub.as_str()));
                        }
                    }
                }
                // The current version before a Legacy one; mono or stereo as asked.
                let rank = |sub: &str| match (sub, want_stereo) {
                    ("Stereo", true) => 0,
                    ("Legacy", _) => 3,
                    ("Stereo", false) => 2,
                    _ => 1,
                };
                hits.sort_by_key(|(_, sub)| rank(sub));
                hits.first().map(|h| h.0)
            })
            .ok_or_else(|| format!("no effect called \"{name}\"; look it up with search_effects"))?;
        // A symbol or name that came back mono (or stereo) when the other was asked for.
        if let (Some(st), Some((base, is_st))) = (stereo, self.cat.hlx_model(number)) {
            if st != is_st {
                if let Some(other) = self.cat.number_for_hlx(&base, st) {
                    return Ok(other);
                }
            }
        }
        Ok(number)
    }

    fn symbol(&self, number: i64) -> String {
        self.cat.symbol(number).unwrap_or("?").to_owned()
    }

    fn name(&self, number: i64) -> String {
        self.cat.info(number).map(|i| i.name.clone()).unwrap_or_else(|| hlx::pretty_model(&self.symbol(number)))
    }

    /// Every knob of a model in the pedal's order: (id, name, description). Impulse data is left out.
    fn knobs(&self, number: i64) -> Vec<(String, String, Option<Param>)> {
        let ids: Vec<String> = usize::try_from(number).ok().and_then(|n| self.cat.sym.get(n)).map(|s| s.params.clone()).unwrap_or_default();
        let mut out = Vec::new();
        for i in 0..=ids.len() {
            let (name, meta) = self.cat.param(number, i);
            let id = match (ids.get(i), &meta) {
                (Some(id), _) => id.clone(),
                // After the listed ones: a single cab's Mic or a delay's Trails, when the model has one.
                (None, Some(m)) => m.id.clone(),
                (None, None) => continue,
            };
            if id != "IrData" {
                out.push((id, name, meta));
            }
        }
        out
    }

    fn dsp_percent_of(&self, number: i64) -> f64 {
        self.cat.dsp_cost(number) / DSP_BUDGET * 100.0
    }

    pub fn search_effects(&self, a: &Value) -> Reply {
        let words: Vec<String> = a.get("query").and_then(Value::as_str).unwrap_or("").split_whitespace().map(str::to_lowercase).collect();
        let category = a.get("category").and_then(Value::as_str).map(norm);
        let device = match a.get("unit") {
            Some(u) => Some(unit_of(Some(u))?),
            None => None,
        };
        let limit = a.get("limit").and_then(Value::as_u64).unwrap_or(40).clamp(1, 200) as usize;
        let mut out = Vec::new();
        let mut total = 0;
        for g in &self.cat.groups {
            if ROUTING.contains(&g.category.as_str()) || category.as_ref().is_some_and(|c| norm(&g.category) != *c) {
                continue;
            }
            // Stereo versions are found through the mono one ("stereo": true when placing it).
            if g.sub == "Stereo" {
                continue;
            }
            for m in &g.models {
                let sym = self.symbol(m.number);
                if device.is_some_and(|d| !self.cat.allowed_on(&sym, d)) {
                    continue;
                }
                let info = crate::modelinfo::info(&sym);
                let based_on = realnames::real(&m.name).or_else(|| info.and_then(|i| i.based_on.clone()));
                let players = info.and_then(|i| i.notable_users.clone());
                let about = info.and_then(|i| i.description.clone());
                let hay =
                    [Some(m.name.clone()), Some(g.category.clone()), Some(g.sub.clone()), based_on.clone(), players.clone(), about.clone()]
                        .into_iter()
                        .flatten()
                        .collect::<Vec<_>>()
                        .join(" ")
                        .to_lowercase();
                if !words.iter().all(|w| hay.contains(w.as_str())) {
                    continue;
                }
                total += 1;
                if out.len() >= limit {
                    continue;
                }
                let stereo =
                    self.cat.hlx_model(m.number).and_then(|(base, _)| self.cat.number_for_hlx(&base, true)).filter(|&n| n != m.number);
                let mut e = json!({
                    "id": sym,
                    "name": m.name,
                    "category": g.category,
                    "group": g.sub,
                    "dsp_percent": (self.dsp_percent_of(m.number) * 10.0).round() / 10.0,
                });
                let o = e.as_object_mut().expect("an object");
                if let Some(b) = based_on {
                    o.insert("based_on".into(), json!(b));
                }
                if let Some(p) = players {
                    o.insert("notable_players".into(), json!(p));
                }
                if stereo.is_some() {
                    o.insert("has_stereo".into(), json!(true));
                }
                out.push(e);
            }
        }
        Ok(json!({ "found": total, "shown": out.len(), "effects": out }))
    }

    pub fn effect_details(&self, a: &Value) -> Reply {
        let number = self.find_effect(text(a, "effect")?, a.get("stereo").and_then(Value::as_bool))?;
        let sym = self.symbol(number);
        let name = self.name(number);
        let knobs: Vec<Value> = self
            .knobs(number)
            .into_iter()
            .map(|(id, kname, meta)| {
                let m = meta.as_ref();
                let mut k = json!({ "id": id, "name": kname });
                let o = k.as_object_mut().expect("an object");
                if let Some(m) = m {
                    o.insert("default".into(), json!(display::format_value(Some(m), m.default)));
                    if !m.choices.is_empty() {
                        o.insert("choices".into(), json!(m.choices));
                    } else if m.value_type == 2 {
                        o.insert("choices".into(), json!(["Off", "On"]));
                    } else {
                        o.insert("min".into(), json!(display::format_value(Some(m), m.min)));
                        o.insert("max".into(), json!(display::format_value(Some(m), m.max)));
                    }
                }
                k
            })
            .collect();
        let info = crate::modelinfo::info(&sym);
        let mut out = json!({
            "id": sym,
            "name": name,
            "category": self.cat.category_name(number),
            "stereo": sym.ends_with("Stereo"),
            "dsp_percent": (self.dsp_percent_of(number) * 10.0).round() / 10.0,
            "knobs": knobs,
        });
        let o = out.as_object_mut().expect("an object");
        if let Some(b) = realnames::real(&name).or_else(|| info.and_then(|i| i.based_on.clone())) {
            o.insert("based_on".into(), json!(b));
        }
        if let Some(about) = crate::modelinfo::about(&sym) {
            o.insert("about".into(), json!(about));
        }
        if let Some(cab) = self.cat.paired_cab(number) {
            o.insert("matching_cab".into(), json!({ "id": self.symbol(cab), "name": self.name(cab) }));
        }
        if self.cat.is_poly(number) {
            o.insert("note".into(), json!("A Poly effect: at most one per path."));
        }
        Ok(out)
    }

    // ------------------------------------------------------------ presets ---

    /// A file named relative to the library, or by its full path.
    pub(super) fn resolve_file(&self, file: &str) -> PathBuf {
        let p = Path::new(file);
        if p.is_absolute() {
            p.to_owned()
        } else {
            self.library.join(p)
        }
    }

    pub fn list_presets(&self, a: &Value) -> Reply {
        let words: Vec<String> = a.get("query").and_then(Value::as_str).unwrap_or("").split_whitespace().map(str::to_lowercase).collect();
        let mut found = Vec::new();
        let mut stack = vec![(self.library.clone(), 0)];
        while let Some((dir, depth)) = stack.pop() {
            let Ok(rd) = std::fs::read_dir(&dir) else { continue };
            for e in rd.flatten() {
                let p = e.path();
                let file_name = e.file_name().to_string_lossy().into_owned();
                if file_name.starts_with('.') {
                    continue;
                }
                if p.is_dir() {
                    if depth < 4 {
                        stack.push((p, depth + 1));
                    }
                    continue;
                }
                let ext = p.extension().and_then(|e| e.to_str()).map(str::to_lowercase);
                if !matches!(ext.as_deref(), Some("hlx" | "hxpreset")) {
                    continue;
                }
                let rel = p.strip_prefix(&self.library).unwrap_or(&p).to_string_lossy().into_owned();
                let lower = rel.to_lowercase();
                if words.iter().all(|w| lower.contains(w.as_str())) {
                    found.push(rel);
                }
            }
        }
        found.sort();
        let total = found.len();
        found.truncate(300);
        Ok(json!({ "library": self.library, "found": total, "files": found }))
    }

    /// A preset file as `.hlx` JSON: a `.hlx` as it is, a pedal preset (`.hxpreset`) converted.
    fn load(&self, file: &str) -> Result<(PathBuf, Value), String> {
        let path = self.resolve_file(file);
        let bytes = std::fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let pedal = path.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("hxpreset"));
        let doc = if pedal {
            let preset = crate::devpreset::DevicePreset::parse(&bytes).map_err(|e| format!("{}: {e}", path.display()))?;
            let name = files::read_name_sidecar(&path)
                .or_else(|| path.file_stem().map(|s| s.to_string_lossy().into_owned()))
                .unwrap_or_else(|| "Preset".into());
            preset.to_hlx(&self.cat, preset.guess_device(), &name)?.0
        } else {
            hlx::parse_text(&String::from_utf8_lossy(&bytes))?
        };
        Ok((path, doc))
    }

    pub fn read_preset(&self, a: &Value) -> Reply {
        let (path, doc) = self.load(text(a, "file")?)?;
        let mut s = self.summary(&doc);
        s.as_object_mut().expect("an object").insert("file".into(), json!(path));
        Ok(s)
    }

    /// A model's number from a block in the file.
    fn number_of_block(&self, doc: &Value, b: &HlxBlock) -> Option<i64> {
        let stereo = hlx::block(doc, b).and_then(|o| o.get("@stereo")).and_then(Value::as_bool).unwrap_or(false);
        self.cat.number_for_hlx(&b.model, stereo)
    }

    /// The effect blocks of one path (`dsp0`, `dsp1`) in the order shown: lane A, then lane B.
    fn path_blocks(doc: &Value, dsp: &str) -> Vec<HlxBlock> {
        hlx::blocks(doc).into_iter().filter(|b| b.dsp == dsp && b.key.starts_with("block")).collect()
    }

    fn cab_of(doc: &Value, b: &HlxBlock) -> Option<HlxBlock> {
        let key = hlx::block(doc, b)?.get("@cab")?.as_str()?.to_owned();
        hlx::blocks(doc).into_iter().find(|c| c.dsp == b.dsp && c.key == key)
    }

    fn knob_values(&self, doc: &Value, b: &HlxBlock, number: Option<i64>) -> Map<String, Value> {
        let mut out = Map::new();
        let Some(o) = hlx::block(doc, b) else { return out };
        for (id, name, meta) in number.map(|n| self.knobs(n)).unwrap_or_default() {
            if let Some(raw) = o.get(&id).and_then(as_raw) {
                out.insert(name, json!(display::format_value(meta.as_ref(), raw)));
            }
        }
        out
    }

    fn dsp_percent(&self, doc: &Value, dsp: &str) -> f64 {
        let cost: f64 = hlx::blocks(doc)
            .iter()
            .filter(|b| b.dsp == dsp)
            .filter_map(|b| self.number_of_block(doc, b))
            .map(|n| self.cat.dsp_cost(n))
            .sum();
        cost / DSP_BUDGET * 100.0
    }

    /// A short label for a block: "path 1 #2 Scream 808".
    fn label(&self, doc: &Value, b: &HlxBlock) -> String {
        let n = Self::path_blocks(doc, &b.dsp).iter().position(|x| x.key == b.key).map(|i| i + 1).unwrap_or(0);
        let name = self.number_of_block(doc, b).map(|n| self.name(n)).unwrap_or_else(|| hlx::pretty_model(&b.model));
        let path = b.dsp.trim_start_matches("dsp").parse::<usize>().unwrap_or(0) + 1;
        if b.key.starts_with("cab") {
            format!("path {path} cab {name}")
        } else {
            format!("path {path} #{n} {name}")
        }
    }

    /// What a preset holds, in the units HX Edit shows.
    pub fn summary(&self, doc: &Value) -> Value {
        let device = snapshots::device(doc);
        let fam = snapshots::family(doc);
        let switches: Vec<(HlxBlock, i64, bool)> = snapshots::all_footswitches(doc);
        let mut paths = Vec::new();
        for dsp in hlx::dsps(doc) {
            let blocks: Vec<Value> = Self::path_blocks(doc, &dsp)
                .iter()
                .enumerate()
                .map(|(i, b)| {
                    let number = self.number_of_block(doc, b);
                    let mut e = json!({
                        "block": i + 1,
                        "id": number.map(|n| self.symbol(n)).unwrap_or_else(|| b.model.clone()),
                        "name": number.map(|n| self.name(n)).unwrap_or_else(|| hlx::pretty_model(&b.model)),
                        "on": b.enabled.unwrap_or(true),
                        "knobs": self.knob_values(doc, b, number),
                    });
                    let o = e.as_object_mut().expect("an object");
                    if b.path == 1 {
                        o.insert("lane".into(), json!("B"));
                    }
                    if let Some(c) = Self::cab_of(doc, b) {
                        let cn = self.number_of_block(doc, &c);
                        o.insert(
                            "cab".into(),
                            json!({
                                "id": cn.map(|n| self.symbol(n)).unwrap_or_else(|| c.model.clone()),
                                "name": cn.map(|n| self.name(n)).unwrap_or_else(|| hlx::pretty_model(&c.model)),
                                "knobs": self.knob_values(doc, &c, cn),
                            }),
                        );
                    }
                    if let Some((_, fs, momentary)) = switches.iter().find(|(s, _, _)| s.dsp == b.dsp && s.key == b.key) {
                        o.insert("footswitch".into(), json!(fs));
                        if *momentary {
                            o.insert("momentary".into(), json!(true));
                        }
                    }
                    e
                })
                .collect();
            if blocks.is_empty() && dsp != "dsp0" {
                continue;
            }
            paths.push(json!({
                "path": dsp.trim_start_matches("dsp").parse::<usize>().unwrap_or(0) + 1,
                "dsp_percent": (self.dsp_percent(doc, &dsp) * 10.0).round() / 10.0,
                "split": hlx::split_active(doc, &dsp),
                "blocks": blocks,
            }));
        }
        // Each snapshot: the blocks it turns off and the knobs it sets (only knobs under snapshot control differ).
        let all = hlx::blocks(doc);
        let find = |dsp: &str, key: &str| all.iter().find(|b| b.dsp == dsp && b.key == key);
        let snaps: Vec<Value> = snapshots::list(doc)
            .into_iter()
            .map(|(i, name)| {
                let s = doc.pointer(&format!("/data/tone/snapshot{i}")).cloned().unwrap_or(Value::Null);
                let mut off = Vec::new();
                for (dsp, keys) in s.get("blocks").and_then(Value::as_object).into_iter().flatten() {
                    for (key, on) in keys.as_object().into_iter().flatten() {
                        if on.as_bool() == Some(false) {
                            if let Some(b) = find(dsp, key) {
                                off.push(self.label(doc, b));
                            }
                        }
                    }
                }
                let mut values = Map::new();
                for (dsp, keys) in s.get("controllers").and_then(Value::as_object).into_iter().flatten() {
                    for (key, knobs) in keys.as_object().into_iter().flatten() {
                        let Some(b) = find(dsp, key) else { continue };
                        let number = self.number_of_block(doc, b);
                        let metas = number.map(|n| self.knobs(n)).unwrap_or_default();
                        for (knob, c) in knobs.as_object().into_iter().flatten() {
                            let Some(raw) = c.get("@value").and_then(as_raw) else { continue };
                            let (kname, meta) =
                                metas.iter().find(|m| &m.0 == knob).map(|m| (m.1.clone(), m.2.clone())).unwrap_or((knob.clone(), None));
                            values.insert(format!("{} / {kname}", self.label(doc, b)), json!(display::format_value(meta.as_ref(), raw)));
                        }
                    }
                }
                json!({ "snapshot": i + 1, "name": name, "blocks_off": off, "knobs": values })
            })
            .collect();
        // What expression pedals, footswitches and MIDI move (snapshot-controlled knobs are in each snapshot's knobs), with
        // the range.
        let controllers: Vec<Value> = snapshots::all_assignments(doc)
            .into_iter()
            .filter(|a| a.src != snapshots::Source::Snapshots)
            .map(|a| {
                let source = match (a.src, a.cc) {
                    (snapshots::Source::Midi, Some(cc)) => format!("MIDI CC {cc}"),
                    (s, _) => s.label(),
                };
                let number = self.number_of_block(doc, &a.block);
                let meta = number.map(|n| self.knobs(n)).unwrap_or_default().into_iter().find(|k| k.0 == a.knob);
                let name = meta.as_ref().map(|k| k.1.clone()).unwrap_or_else(|| a.knob.clone());
                let param = meta.and_then(|k| k.2);
                json!({
                    "source": source,
                    "moves": format!("{} / {name}", self.label(doc, &a.block)),
                    "from": display::format_value(param.as_ref(), a.lo),
                    "to": display::format_value(param.as_ref(), a.hi),
                })
            })
            .collect();
        json!({
            "controllers": controllers,
            "name": hlx::name(doc),
            "unit": crate::units::unit_name(device),
            "tempo": hlx::tempo(doc),
            "paths": paths,
            "snapshots": snaps,
            "limits": {
                "blocks_per_path": fam.positions.min(fam.max_blocks),
                "paths": fam.paths,
                "snapshots": fam.snapshot_count,
                "footswitches": fam.fs_count,
            },
        })
    }

    // ----------------------------------------------------- building blocks ---

    /// Set knobs from `{"Drive": 4.5, "Mix": "30%"}`. With `snapshot`, only in the snapshot that is selected (the knob comes
    /// under snapshot control, as when turned in the editor); without, in every snapshot.
    fn set_knobs(&self, doc: &mut Value, b: &HlxBlock, number: i64, knobs: &Value, snapshot: bool) -> Result<(), String> {
        let Some(map) = knobs.as_object() else { return Err("knob settings must be an object like {\"Drive\": 4.5}".into()) };
        let all = self.knobs(number);
        for (key, v) in map {
            let k = norm(key);
            let Some((id, name, meta)) = all.iter().find(|(id, name, _)| norm(id) == k || norm(name) == k) else {
                let names: Vec<&str> = all.iter().map(|k| k.1.as_str()).collect();
                return Err(format!("{} has no knob \"{key}\"; its knobs are {}", self.name(number), names.join(", ")));
            };
            let raw = raw_value(meta.as_ref(), v).ok_or_else(|| {
                let hint = meta.as_ref().map(|m| {
                    if m.choices.is_empty() {
                        format!(" (from {} to {})", display::format_value(Some(m), m.min), display::format_value(Some(m), m.max))
                    } else {
                        format!(" (one of {})", m.choices.join(", "))
                    }
                });
                format!("{} {name}: {v} is not a value it takes{}", self.name(number), hint.unwrap_or_default())
            })?;
            let value = stored(meta.as_ref(), raw);
            let old = hlx::block(doc, b).and_then(|o| o.get(id)).cloned().unwrap_or(Value::Null);
            hlx::block_mut(doc, b).ok_or("the block is gone")?.insert(id.clone(), value.clone());
            if snapshot {
                snapshots::knob_moved(doc, b, id, &old);
            } else {
                for (i, _) in snapshots::list(doc) {
                    let at = format!("/data/tone/snapshot{i}/controllers/{}/{}/{id}", b.dsp, b.key);
                    if let Some(m) = doc.pointer_mut(&at).and_then(Value::as_object_mut) {
                        m.insert("@value".into(), value.clone());
                    }
                }
            }
        }
        Ok(())
    }

    /// Turn a block on or off: in the selected snapshot only, or in every snapshot.
    fn set_on(doc: &mut Value, b: &HlxBlock, on: bool, snapshot: bool) -> Result<(), String> {
        hlx::block_mut(doc, b).ok_or("the block is gone")?.insert("@enabled".into(), json!(on));
        if snapshot {
            snapshots::block_switched(doc);
        } else {
            for (i, _) in snapshots::list(doc) {
                if let Some(m) = tone_obj(doc, &[&format!("snapshot{i}"), "blocks", &b.dsp]) {
                    m.insert(b.key.clone(), json!(on));
                }
            }
        }
        Ok(())
    }

    /// Knob and on/off changes for one block, from a request's `on`, `knobs` and `cab_knobs`.
    fn apply_changes(&self, doc: &mut Value, b: &HlxBlock, c: &Value, snapshot: bool) -> Result<(), String> {
        let number = self.number_of_block(doc, b).ok_or_else(|| format!("{} is not in the effects list", b.model))?;
        if let Some(on) = c.get("on").and_then(Value::as_bool) {
            Self::set_on(doc, b, on, snapshot)?;
        }
        if let Some(k) = c.get("knobs") {
            self.set_knobs(doc, b, number, k, snapshot)?;
        }
        if let Some(k) = c.get("cab_knobs") {
            let cab = Self::cab_of(doc, b).ok_or_else(|| format!("{} has no cab of its own", self.name(number)))?;
            let cn = self.number_of_block(doc, &cab).ok_or("the cab is not in the effects list")?;
            self.set_knobs(doc, &cab, cn, k, snapshot)?;
        }
        Ok(())
    }

    /// Put the effect a block request names at a place (into the block there, replacing it, when `at.key` is given).
    fn place(&self, doc: &mut Value, at: Place, spec: &Value, device: i64) -> Result<HlxBlock, String> {
        let Place { dsp, lane, position, key } = at;
        let effect = text(spec, "effect")?;
        let number = self.find_effect(effect, spec.get("stereo").and_then(Value::as_bool))?;
        let sym = self.symbol(number);
        let category = self.cat.category_name(number);
        if ROUTING.contains(&category.as_str()) {
            return Err(format!("{} is routing, not an effect", self.name(number)));
        }
        let unit = crate::units::unit_name(device);
        if !self.cat.allowed_on(&sym, device) {
            return Err(format!("{} can't run on the {unit}", self.name(number)));
        }
        let cab = match spec.get("cab") {
            Some(Value::String(s)) if s.eq_ignore_ascii_case("none") => None,
            Some(Value::String(s)) => {
                let c = self.find_effect(s, None)?;
                if self.cat.category_name(c) != "Cab" {
                    return Err(format!("{} is not a cab", self.name(c)));
                }
                Some(c)
            }
            Some(Value::Null) => None,
            Some(other) => return Err(format!("\"cab\" must be a cab's name or \"none\", not {other}")),
            // An amp gets its matching cab, as HX Edit's Amp+Cab does.
            None if category == "Amp" => self.cat.paired_cab(number),
            None => None,
        };
        if cab.is_some() && category != "Amp" {
            return Err(format!("only an amp carries a cab; place {} as a block of its own instead", self.name(cab.unwrap_or(number))));
        }
        let (model, stereo) = self.cat.hlx_model(number).ok_or("not in the effects list")?;
        let params = self.cat.default_values(number);
        let cab_model = cab.and_then(|c| self.cat.hlx_model(c).map(|(m, _)| (m, self.cat.default_values(c))));
        if let Some(old) = key {
            let was = doc.pointer(&format!("/data/tone/{dsp}/{old}/@model")).and_then(Value::as_str);
            if was.is_some_and(|w| w != model) {
                hlx::drop_knob_controllers(doc, dsp, old);
            }
        }
        let new =
            hlx::NewModel { model: &model, stereo, params: &params, cab: cab_model.as_ref().map(|(m, p)| (m.as_str(), p.as_slice())) };
        let k = hlx::place_model(doc, dsp, lane, position, key, &new).ok_or("could not place the block")?;
        let b = hlx::blocks(doc).into_iter().find(|b| b.dsp == dsp && b.key == k).ok_or("could not place the block")?;
        if key.is_none() {
            Self::set_on(doc, &b, spec.get("on").and_then(Value::as_bool).unwrap_or(true), false)?;
        }
        self.apply_changes(doc, &b, spec, false)?;
        if let Some(fs) = spec.get("footswitch").and_then(Value::as_i64) {
            let fam = snapshots::family_of_device(device);
            if !(1..=fam.fs_count).contains(&fs) {
                return Err(format!("the {unit} has footswitches 1 to {}", fam.fs_count));
            }
            let label = spec.get("label").and_then(Value::as_str).map(str::to_owned).unwrap_or_else(|| self.name(number));
            snapshots::set_footswitch(doc, &b, Some(fs), spec.get("momentary").and_then(Value::as_bool).unwrap_or(false), &label);
        }
        Ok(b)
    }

    /// What must hold before a preset is saved: the unit's block count, the DSP estimate, one Poly effect per path.
    fn check(&self, doc: &Value) -> Result<Vec<String>, String> {
        let fam = snapshots::family(doc);
        let limit = fam.positions.min(fam.max_blocks);
        let mut notes = Vec::new();
        for dsp in hlx::dsps(doc) {
            let blocks = Self::path_blocks(doc, &dsp);
            let path = dsp.trim_start_matches("dsp").parse::<usize>().unwrap_or(0) + 1;
            if blocks.len() as i64 > limit {
                return Err(format!("path {path} has {} blocks; the {} holds {limit}", blocks.len(), fam.name));
            }
            let pct = self.dsp_percent(doc, &dsp);
            if pct > 100.0 {
                return Err(format!("path {path} would need about {pct:.0}% of its DSP; take something out or pick lighter effects"));
            }
            if pct > 95.0 {
                notes.push(format!("path {path} is at about {pct:.0}% DSP and may not fit on the pedal"));
            }
            let polys = blocks.iter().filter(|b| self.number_of_block(doc, b).is_some_and(|n| self.cat.is_poly(n))).count();
            if polys > 1 {
                return Err(format!("path {path} has {polys} Poly effects; a path runs one"));
            }
        }
        if hlx::name(doc).chars().count() > PRESET_NAME_MAX {
            notes.push(format!("the pedal shows only the first {PRESET_NAME_MAX} characters of the name"));
        }
        if snapshots::list(doc).iter().any(|(_, n)| n.chars().count() > SNAPSHOT_NAME_MAX) {
            notes.push(format!("the pedal shows only the first {SNAPSHOT_NAME_MAX} characters of a snapshot name"));
        }
        Ok(notes)
    }

    /// Write a preset as a new file in the Claude folder (never over an existing one).
    fn save(&self, doc: &Value) -> Result<PathBuf, String> {
        let dir = self.library.join(FOLDER);
        std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        let path = files::unique_path(&dir, &format!("{}.hlx", crate::device::sanitize(&hlx::name(doc))));
        let bytes = serde_json::to_vec_pretty(doc).map_err(|e| e.to_string())?;
        files::write_atomic(&path, &bytes).map_err(|e| format!("{}: {e}", path.display()))?;
        Ok(path)
    }

    fn saved(&self, doc: &Value, notes: Vec<String>) -> Reply {
        let path = self.save(doc)?;
        let mut s = self.summary(doc);
        let o = s.as_object_mut().expect("an object");
        o.insert("saved_to".into(), json!(path));
        if !notes.is_empty() {
            o.insert("notes".into(), json!(notes));
        }
        Ok(s)
    }

    /// A preset from the pedal kept as a new file in the Claude folder (checked like any other).
    pub(super) fn save_copy(&self, doc: &Value) -> Reply {
        let notes = self.check(doc).unwrap_or_else(|e| vec![e]);
        self.saved(doc, notes)
    }

    // -------------------------------------------------------------- create ---

    pub fn create_preset(&self, a: &Value) -> Reply {
        let device = unit_of(a.get("unit"))?;
        let fam = snapshots::family_of_device(device);
        let name = text(a, "name")?.trim().to_owned();
        let paths = a
            .get("paths")
            .and_then(Value::as_array)
            .filter(|p| !p.is_empty())
            .ok_or("\"paths\" is required: a list of paths, each a list of blocks")?;
        if paths.len() > fam.paths {
            return Err(format!("the {} has {} path(s)", fam.name, fam.paths));
        }
        let limit = fam.positions.min(fam.max_blocks);
        let mut doc = hlx::blank_for(&name, device);
        // Each block's name for the snapshots to refer to: its "ref", else the effect as written.
        let mut refs: Vec<(String, usize, HlxBlock)> = Vec::new();
        for (pi, blocks) in paths.iter().enumerate() {
            let blocks = blocks.as_array().ok_or("each path is a list of blocks")?;
            if blocks.len() as i64 > limit {
                return Err(format!("path {} has {} blocks; the {} holds {limit} per path", pi + 1, blocks.len(), fam.name));
            }
            let dsp = format!("dsp{pi}");
            for (pos, spec) in blocks.iter().enumerate() {
                let b = self
                    .place(&mut doc, Place { dsp: &dsp, lane: 0, position: pos as i64, key: None }, spec, device)
                    .map_err(|e| format!("path {} block {}: {e}", pi + 1, pos + 1))?;
                let r = spec.get("ref").or_else(|| spec.get("effect")).and_then(Value::as_str).unwrap_or_default();
                refs.push((norm(r), pi + 1, b));
            }
        }
        if let Some(t) = a.get("tempo").and_then(Value::as_f64) {
            hlx::set_tempo(&mut doc, t.clamp(30.0, 240.0));
        }
        snapshots::store_current(&mut doc);
        if let Some(snaps) = a.get("snapshots").and_then(Value::as_array).filter(|s| !s.is_empty()) {
            if snaps.len() > fam.snapshot_count {
                return Err(format!("the {} has {} snapshots", fam.name, fam.snapshot_count));
            }
            for _ in 1..snaps.len() {
                snapshots::add(&mut doc).ok_or("could not add a snapshot")?;
            }
            for (i, s) in snaps.iter().enumerate() {
                if let Some(n) = s.get("name").and_then(Value::as_str) {
                    snapshots::rename(&mut doc, i, n);
                }
            }
            for (i, s) in snaps.iter().enumerate() {
                let Some(changes) = s.get("changes").and_then(Value::as_array) else { continue };
                snapshots::select(&mut doc, i);
                for c in changes {
                    let b = Self::find_ref(&refs, c).map_err(|e| format!("snapshot {}: {e}", i + 1))?;
                    self.apply_changes(&mut doc, &b, c, true).map_err(|e| format!("snapshot {}: {e}", i + 1))?;
                }
            }
            snapshots::select(&mut doc, 0);
        }
        let notes = self.check(&doc)?;
        self.saved(&doc, notes)
    }

    /// The block a snapshot change names: its "ref" (or effect), or `path` + 1-based `block`.
    fn find_ref(refs: &[(String, usize, HlxBlock)], c: &Value) -> Result<HlxBlock, String> {
        match c.get("block") {
            Some(Value::String(s)) => {
                let hits: Vec<&(String, usize, HlxBlock)> = refs.iter().filter(|r| r.0 == norm(s)).collect();
                match hits.as_slice() {
                    [one] => Ok(one.2.clone()),
                    [] => Err(format!("no block called \"{s}\"")),
                    _ => Err(format!("more than one block is called \"{s}\"; give each a \"ref\"")),
                }
            }
            Some(Value::Number(n)) => {
                let path = c.get("path").and_then(Value::as_u64).unwrap_or(1) as usize;
                let i = n.as_u64().unwrap_or(0) as usize;
                refs.iter()
                    .filter(|r| r.1 == path)
                    .nth(i.wrapping_sub(1))
                    .map(|r| r.2.clone())
                    .ok_or_else(|| format!("path {path} has no block {n}"))
            }
            _ => Err("each change names its \"block\"".into()),
        }
    }

    /// A knob of a .hlx block on an expression pedal, a footswitch or a MIDI CC, with its range (or off it: source "none").
    fn hlx_controller(&self, doc: &mut Value, b: &HlxBlock, fam: snapshots::Family, ctl: &Value) -> Result<(), String> {
        use snapshots::Source;
        let number = self.number_of_block(doc, b).ok_or_else(|| format!("{} is not in the effects list", b.model))?;
        let name = ctl.get("knob").and_then(Value::as_str).ok_or("controller needs \"knob\"")?;
        let all = self.knobs(number);
        let (id, kname, meta) = all
            .iter()
            .find(|(id, n, _)| norm(id) == norm(name) || norm(n) == norm(name))
            .cloned()
            .ok_or_else(|| format!("{} has no knob \"{name}\"", self.name(number)))?;
        let source = ctl.get("source").and_then(Value::as_str).ok_or("controller needs \"source\": EXP 1, FS 3, MIDI CC 11 or none")?;
        let t: String = source.to_ascii_lowercase().chars().filter(|c| !c.is_whitespace()).collect();
        let num = |p: &[&str]| p.iter().find_map(|p| t.strip_prefix(p).and_then(|r| r.parse::<i64>().ok()));
        let bad = || format!("source is EXP 1 to {}, FS 1 to {}, MIDI CC 0 to 127, or none (not {source})", fam.exp_count, fam.fs_count);
        let (src, cc) = if matches!(t.as_str(), "none" | "off") {
            (None, None)
        } else if let Some(n) = num(&["expression", "exp"]) {
            ((1..=fam.exp_count).contains(&n).then_some((Some(Source::Exp(n)), None))).ok_or_else(bad)?
        } else if let Some(n) = num(&["footswitch", "fs"]) {
            ((1..=fam.fs_count).contains(&n).then_some((Some(Source::Footswitch(n)), None))).ok_or_else(bad)?
        } else if let Some(n) = num(&["midicc", "cc", "midi"]) {
            ((0..=127).contains(&n).then_some((Some(Source::Midi), Some(n)))).ok_or_else(bad)?
        } else {
            return Err(bad());
        };
        let (lo, hi) = meta.as_ref().map(|m| (m.min, m.max)).unwrap_or((0.0, 1.0));
        let bound = |key: &str, default: f64| -> Result<f64, String> {
            match ctl.get(key) {
                None => Ok(default),
                Some(v) => raw_value(meta.as_ref(), v).ok_or_else(|| format!("{kname}: {v} is not a value it takes")),
            }
        };
        let (from, to) = (bound("from", lo)?, bound("to", hi)?);
        snapshots::assign(doc, b, &id, src, from, to, cc);
        Ok(())
    }

    // ---------------------------------------------------------------- edit ---

    /// The block `path` (1-based, default 1) / `block` (1-based) of a preset.
    fn block_at(doc: &Value, c: &Value) -> Result<HlxBlock, String> {
        let path = c.get("path").and_then(Value::as_u64).unwrap_or(1).max(1) as usize;
        let n = c.get("block").and_then(Value::as_u64).ok_or("\"block\" (its number in the path, from 1) is required")? as usize;
        Self::path_blocks(doc, &format!("dsp{}", path - 1))
            .into_iter()
            .nth(n.wrapping_sub(1))
            .ok_or_else(|| format!("path {path} has no block {n}"))
    }

    pub fn edit_preset(&self, a: &Value) -> Reply {
        let (from, mut doc) = self.load(text(a, "file")?)?;
        let device = snapshots::device(&doc);
        let changes = a.get("changes").and_then(Value::as_array).ok_or("\"changes\" is required")?;
        for (i, c) in changes.iter().enumerate() {
            self.edit_one(&mut doc, device, c).map_err(|e| format!("change {}: {e}", i + 1))?;
        }
        if let Some(n) = a.get("name").and_then(Value::as_str).filter(|n| !n.trim().is_empty()) {
            hlx::set_name(&mut doc, n.trim());
        }
        let notes = self.check(&doc)?;
        let mut out = self.saved(&doc, notes)?;
        out.as_object_mut().expect("an object").insert("edited_from".into(), json!(from));
        Ok(out)
    }

    fn edit_one(&self, doc: &mut Value, device: i64, c: &Value) -> Result<(), String> {
        let fam = snapshots::family_of_device(device);
        match text(c, "op")? {
            "set" => {
                let b = Self::block_at(doc, c)?;
                match c.get("snapshot") {
                    Some(s) => {
                        let i = snapshot_index(doc, s)?;
                        let cur = snapshots::current(doc);
                        snapshots::select(doc, i);
                        self.apply_changes(doc, &b, c, true)?;
                        snapshots::select(doc, cur);
                    }
                    None => self.apply_changes(doc, &b, c, false)?,
                }
                if let Some(ctl) = c.get("controller") {
                    self.hlx_controller(doc, &b, fam, ctl)?;
                }
                if let Some(fs) = c.get("footswitch") {
                    match fs.as_i64() {
                        Some(n) if (1..=fam.fs_count).contains(&n) => {
                            let label = self.number_of_block(doc, &b).map(|n| self.name(n)).unwrap_or_default();
                            snapshots::set_footswitch(
                                doc,
                                &b,
                                Some(n),
                                c.get("momentary").and_then(Value::as_bool).unwrap_or(false),
                                &label,
                            );
                        }
                        Some(0) => snapshots::set_footswitch(doc, &b, None, false, ""),
                        _ => return Err(format!("footswitch is 1 to {} (0 takes it off)", fam.fs_count)),
                    }
                }
                Ok(())
            }
            "add" => {
                let path = c.get("path").and_then(Value::as_u64).unwrap_or(1).max(1) as usize;
                if path > fam.paths {
                    return Err(format!("the {} has {} path(s)", fam.name, fam.paths));
                }
                let dsp = format!("dsp{}", path - 1);
                if path > 1 && doc.pointer(&format!("/data/tone/{dsp}/inputA")).is_none() {
                    return Err(format!("this preset has no path {path}"));
                }
                let lane_a: Vec<HlxBlock> = Self::path_blocks(doc, &dsp).into_iter().filter(|b| b.path == 0).collect();
                let positions = fam.positions;
                let end = lane_a.iter().map(|b| b.position + 1).max().unwrap_or(0);
                let at = match c.get("at").and_then(Value::as_u64) {
                    // Before the at-th block: everything from there moves one place on.
                    Some(n) if (n as usize) <= lane_a.len() && n >= 1 => {
                        if hlx::split_active(doc, &dsp) {
                            return Err("this path is split; add at the end instead".into());
                        }
                        let p = lane_a[n as usize - 1].position;
                        if end >= positions {
                            return Err(format!("path {path} has no free place"));
                        }
                        for b in lane_a.iter().rev().filter(|b| b.position >= p) {
                            if let Some(o) = hlx::block_mut(doc, b) {
                                o.insert("@position".into(), json!(b.position + 1));
                            }
                        }
                        p
                    }
                    _ => {
                        // At the end: the first free place after the last block.
                        if end >= positions {
                            return Err(format!("path {path} has no free place at the end"));
                        }
                        end
                    }
                };
                self.place(doc, Place { dsp: &dsp, lane: 0, position: at, key: None }, c, device)?;
                Ok(())
            }
            "remove" => {
                let b = Self::block_at(doc, c)?;
                hlx::remove_block(doc, &b);
                Ok(())
            }
            "replace" => {
                let b = Self::block_at(doc, c)?;
                self.place(doc, Place { dsp: &b.dsp, lane: b.path, position: b.position, key: Some(&b.key) }, c, device)?;
                Ok(())
            }
            "snapshot_name" => {
                let n = c.get("snapshot").and_then(Value::as_u64).ok_or("\"snapshot\" (its number, from 1) is required")? as usize;
                if n == 0 || n > fam.snapshot_count {
                    return Err(format!("the {} has snapshots 1 to {}", fam.name, fam.snapshot_count));
                }
                // A snapshot not used yet is made, copying the current one.
                while snapshots::list(doc).len() < n {
                    snapshots::store_current(doc);
                    snapshots::add(doc).ok_or("could not add a snapshot")?;
                }
                snapshots::rename(doc, n - 1, text(c, "name")?);
                Ok(())
            }
            "tempo" => {
                let bpm = c.get("bpm").and_then(Value::as_f64).ok_or("\"bpm\" is required")?;
                hlx::set_tempo(doc, bpm.clamp(30.0, 240.0));
                Ok(())
            }
            other => Err(format!("unknown op \"{other}\": use set, add, remove, replace, snapshot_name or tempo")),
        }
    }
}
