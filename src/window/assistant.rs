//! The assistant bridge: an AI assistant (`tonestrand --mcp`, another process) uses the connected pedal through this
//! window, so the window always shows what it did and every pedal rule holds (backups first, `encode_checked`, pacing).
//!
//! Off until the person turns it on (Settings > Pedal). Then a server on 127.0.0.1 (a free port) takes one JSON request
//! per connection, carrying a random token; the port and token are in `assistant-bridge.json` next to the settings
//! (readable by this user only), which is removed when the bridge stops. Requests are handled here on the window's
//! thread, as clicks would be. One that waits for the pedal is followed by `Cmd::Marker`: the pedal thread runs
//! commands in order, so its answer means the request is done, and the errors that came before it are the request's.
//! Storing anything in a slot needs a second setting, and asks first like a click does (Settings > General > Ask before).

use super::*;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc::Sender;

use serde_json::{json, Value as Json};

use crate::devpreset::Kind;
use crate::msgpack::Value;

/// How long a request may wait for the pedal (or for the person to confirm) before it is answered with an error.
const WAIT: Duration = Duration::from_secs(150);

pub struct Request {
    pub op: String,
    pub args: Json,
    pub reply: Sender<Result<Json, String>>,
}

/// What a request answers once the pedal has done its part.
enum Then {
    /// What the pedal said.
    Done,
    /// The preset list of this setlist.
    Presets(i64),
    /// A slot's preset (`Purpose::Peek`); also as .hlx when `hlx`. `loaded` is the preset loaded when it was asked for.
    Slot { setlist: i64, index: i64, hlx: bool, loaded: Option<(i64, i64)> },
    /// The loaded preset as the window now has it.
    Live,
}

struct Pending {
    /// The marker that ends it; None while the person has not yet confirmed a write.
    marker: Option<u64>,
    /// The confirm dialog's text for a write waiting for the person.
    asked: Option<String>,
    reply: Sender<Result<Json, String>>,
    then: Then,
    errors: Vec<String>,
    notes: Vec<String>,
    peeked: Option<Option<Vec<u8>>>,
    since: Instant,
    /// Controller ranges and CC numbers to put in the window's copy once the pedal has done the request (it sends no fresh
    /// copy after a range change).
    fixes: Vec<CtlFix>,
}

/// A controller's range or CC as sent to the pedal: (wire, cab, knob, from, to, cc).
#[derive(Clone)]
struct CtlFix {
    wire: i64,
    cab: bool,
    index: usize,
    min: Option<Value>,
    max: Option<Value>,
    cc: Option<i64>,
}

#[derive(Default)]
pub(super) struct Assistant {
    rx: Option<Receiver<Request>>,
    pending: Vec<Pending>,
    next_marker: u64,
    file: Option<PathBuf>,
    /// The bridge could not start (the reason); not tried again until the setting is turned off and on.
    failed: Option<String>,
    /// Controller fixes of the request being handled, for its `Pending`.
    next_fixes: Vec<CtlFix>,
    /// The assistant has changed the loaded preset (edit buffer) since it was loaded or saved: loading another one, or
    /// trying a file in its place, would throw that away, so it must say it means to.
    edited_live: bool,
}

/// A request handled at once, or one that waits for the pedal.
enum Step {
    Now(Result<Json, String>),
    Wait(Then),
    /// A write waiting for the person's yes in the confirm dialog (already put up).
    Confirm(Then),
}

// ------------------------------------------------------------------ server ---

fn same_token(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn serve_one(stream: TcpStream, token: &str, tx: &Sender<Request>, ctx: &egui::Context) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
    let mut line = String::new();
    let read = BufReader::new(&stream).take(32 * 1024 * 1024).read_line(&mut line);
    let answer = match read.map_err(|e| e.to_string()).and_then(|_| serde_json::from_str::<Json>(&line).map_err(|e| e.to_string())) {
        Err(e) => Err(format!("bad request: {e}")),
        Ok(req) if !same_token(req.get("token").and_then(Json::as_str).unwrap_or(""), token) => Err("wrong token".into()),
        Ok(req) => {
            let (reply, answer) = std::sync::mpsc::channel();
            let op = req.get("op").and_then(Json::as_str).unwrap_or("").to_owned();
            let args = req.get("args").cloned().unwrap_or_else(|| json!({}));
            if tx.send(Request { op, args, reply }).is_err() {
                Err("ToneStrand's assistant access was turned off".into())
            } else {
                ctx.request_repaint();
                answer.recv_timeout(WAIT + Duration::from_secs(10)).unwrap_or_else(|_| Err("ToneStrand did not answer in time".into()))
            }
        }
    };
    let out = match answer {
        Ok(r) => json!({ "ok": true, "result": r }),
        Err(e) => json!({ "ok": false, "error": e }),
    };
    let mut w = &stream;
    let _ = writeln!(w, "{out}").and_then(|_| w.flush());
}

/// Start the server: the requests it takes, and the file that tells the assistant where it is.
fn start(ctx: egui::Context) -> Result<(Receiver<Request>, PathBuf), String> {
    let listener = TcpListener::bind(("127.0.0.1", 0)).map_err(|e| e.to_string())?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    let token = crate::tone3000::pkce::random_token(32)?;
    let file = crate::mcp::bridge_file().ok_or("no settings folder")?;
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let body = json!({ "port": port, "token": token, "pid": std::process::id() }).to_string();
    crate::files::write_atomic(&file, body.as_bytes()).map_err(|e| e.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600));
    }
    let (tx, rx) = channel();
    std::thread::Builder::new()
        .name("assistant-bridge".into())
        .spawn(move || {
            for stream in listener.incoming().flatten() {
                let (tx, token, ctx) = (tx.clone(), token.clone(), ctx.clone());
                let _ = std::thread::Builder::new().name("assistant-request".into()).spawn(move || serve_one(stream, &token, &tx, &ctx));
            }
        })
        .map_err(|e| e.to_string())?;
    Ok((rx, file))
}

// --------------------------------------------------------------- arguments ---

fn arg_str<'a>(a: &'a Json, key: &str) -> Result<&'a str, String> {
    a.get(key).and_then(Json::as_str).filter(|s| !s.trim().is_empty()).ok_or_else(|| format!("\"{key}\" is required"))
}

/// A slot label ("12B", "3a") as the slot's number from 0.
pub(super) fn parse_slot(label: &str) -> Option<i64> {
    let t = label.trim().to_ascii_uppercase();
    let (digits, letter) = t.split_at(t.len().checked_sub(1)?);
    let bank: i64 = digits.parse().ok().filter(|b| *b >= 1)?;
    let l = letter.chars().next()?;
    let k = "ABC".find(l)? as i64;
    Some((bank - 1) * 3 + k)
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    let s = s.trim();
    s.len().is_multiple_of(2).then_some(())?;
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok()).collect()
}

/// A raw value of the same kind as `old` (a whole number stays whole), for controller bounds.
fn typed(old: &Value, x: f64) -> Value {
    match old {
        Value::Int(_, f) => Value::Int(x.round() as i64, *f),
        Value::F32(_) => Value::F32(x as f32),
        Value::Bool(_) => Value::Bool(x >= 0.5),
        _ => Value::F64(x),
    }
}

/// A controller named by a person or an assistant: "EXP 1", "FS 3", "MIDI CC 11", or "none" (None). The controller's number,
/// and the CC for MIDI.
fn parse_source(text: &str, fam: crate::snapshots::Family) -> Result<Option<(i64, Option<i64>)>, String> {
    use crate::snapshots::Source;
    let t: String = text.to_ascii_lowercase().chars().filter(|c| !c.is_whitespace()).collect();
    let num = |s: &str| s.parse::<i64>().ok();
    let bad = || format!("source is EXP 1 to {}, FS 1 to {}, MIDI CC 0 to 127, or none (not {text})", fam.exp_count, fam.fs_count);
    if matches!(t.as_str(), "none" | "off" | "") {
        return Ok(None);
    }
    for p in ["expression", "exp"] {
        if let Some(n) = t.strip_prefix(p).and_then(num) {
            return if (1..=fam.exp_count).contains(&n) { Ok(Some((Source::Exp(n).code(fam), None))) } else { Err(bad()) };
        }
    }
    for p in ["footswitch", "fs"] {
        if let Some(n) = t.strip_prefix(p).and_then(num) {
            return if (1..=fam.fs_count).contains(&n) { Ok(Some((Source::Footswitch(n).code(fam), None))) } else { Err(bad()) };
        }
    }
    for p in ["midicc", "cc", "midi"] {
        if let Some(n) = t.strip_prefix(p).and_then(num) {
            return if (0..=127).contains(&n) { Ok(Some((Source::Midi.code(fam), Some(n)))) } else { Err(bad()) };
        }
    }
    Err(bad())
}

// -------------------------------------------------------------- summaries ---

fn knob_map(cat: &Catalog, model: Option<i64>, values: &[Value]) -> serde_json::Map<String, Json> {
    let mut out = serde_json::Map::new();
    for (i, v) in values.iter().enumerate() {
        let (name, meta) = match model {
            Some(m) => cat.param(m, i),
            None => (format!("Setting {}", i + 1), None),
        };
        if meta.as_ref().is_some_and(|m| m.id == "IrData") {
            continue;
        }
        if let Some(x) = v.as_f64() {
            out.insert(name, json!(crate::catalog::format_value(meta.as_ref(), x)));
        }
    }
    out
}

/// What a pedal preset holds, in the units HX Edit shows, with each block's path and position (as the live tools
/// take them, from 1) and the free places.
pub(super) fn device_summary(preset: &DevicePreset, cat: &Catalog) -> Json {
    let slots = preset.slots();
    let names = preset.snapshot_names();
    let fam = crate::snapshots::family_of_device(preset.guess_device());
    let mut paths: Vec<Json> = Vec::new();
    let mut all_paths: Vec<i64> = slots.iter().map(|s| s.path).collect();
    all_paths.dedup();
    let label = |s: &crate::devpreset::SlotView| {
        let n = s.model.map(|m| cat.model_name(m)).unwrap_or_default();
        format!("{}.{} {n}", s.path + 1, s.position + 1)
    };
    for p in all_paths {
        let mut blocks = Vec::new();
        let mut free = Vec::new();
        for s in slots.iter().filter(|s| s.path == p) {
            match s.kind {
                Kind::Block => {
                    let mut b = json!({
                        "path": p + 1,
                        "position": s.position + 1,
                        "id": s.model.and_then(|m| cat.symbol(m)).unwrap_or("?"),
                        "name": s.model.map(|m| cat.model_name(m)).unwrap_or_default(),
                        "on": s.enabled.unwrap_or(true),
                        "knobs": knob_map(cat, s.model, &s.values),
                    });
                    let o = b.as_object_mut().expect("an object");
                    if let Some(c) = s.paired {
                        o.insert(
                            "cab".into(),
                            json!({ "id": cat.symbol(c).unwrap_or("?"), "name": cat.model_name(c), "knobs": knob_map(cat, Some(c), &preset.paired_values(s.path, s.position)) }),
                        );
                    }
                    if let Some(fs) = preset.block_footswitch(s.wire_block()) {
                        o.insert("footswitch".into(), json!(fs));
                    }
                    blocks.push(b);
                }
                Kind::Empty => free.push(s.position + 1),
                _ => {}
            }
        }
        if blocks.is_empty() && free.is_empty() {
            continue;
        }
        paths.push(json!({ "path": p + 1, "split": preset.split_active(p), "blocks": blocks, "free_positions": free }));
    }
    let on_snapshots: Vec<String> = preset
        .controllers()
        .into_iter()
        .filter(|c| c.kind == 0 && c.controller == fam.snapshots_ctrl)
        .filter_map(|c| {
            let s = slots.iter().find(|s| s.wire_block() == c.wire)?;
            let model = if c.cab { s.paired } else { s.model }?;
            Some(format!("{} / {}", label(s), cat.param(model, c.index).0))
        })
        .collect();
    // What expression pedals, footswitches and MIDI move (snapshots are `knobs_on_snapshots` above), with the range.
    let controllers: Vec<Json> = preset
        .controllers()
        .into_iter()
        .filter(|c| c.controller != fam.snapshots_ctrl)
        .map(|c| {
            let source = match crate::snapshots::Source::from_code(c.controller, fam) {
                Some(crate::snapshots::Source::Midi) => format!("MIDI CC {}", c.cc),
                Some(s) => s.label(),
                None => format!("controller {}", c.controller),
            };
            let slot = slots.iter().find(|s| s.wire_block() == c.wire);
            let mut e = json!({ "source": source });
            let o = e.as_object_mut().expect("an object");
            match (c.kind, slot) {
                (0, Some(s)) => {
                    let model = if c.cab { s.paired } else { s.model };
                    let (knob, meta) = model.map(|m| cat.param(m, c.index)).unwrap_or((format!("Setting {}", c.index + 1), None));
                    let shown = |v: &Value| v.as_f64().map(|x| crate::catalog::format_value(meta.as_ref(), x));
                    o.insert("moves".into(), json!(format!("{} / {}{knob}", label(s), if c.cab { "cab " } else { "" })));
                    o.insert("from".into(), json!(shown(&c.min)));
                    o.insert("to".into(), json!(shown(&c.max)));
                }
                (2, Some(s)) => {
                    o.insert("moves".into(), json!(format!("{} / on and off", label(s))));
                }
                _ => {
                    o.insert("moves".into(), json!("a preset setting"));
                }
            }
            e
        })
        .collect();
    let snapshots: Vec<Json> = names
        .iter()
        .enumerate()
        .map(|(i, n)| {
            let off: Vec<String> = slots
                .iter()
                .filter(|s| s.kind == Kind::Block)
                .filter(|s| preset.snapshot_enabled(i, s.wire_block().max(0) as usize) == Some(false))
                .map(label)
                .collect();
            json!({ "snapshot": i + 1, "name": n, "blocks_off": off })
        })
        .collect();
    json!({
        "unit": crate::units::unit_name(preset.guess_device()),
        "tempo": preset.tempo(),
        "paths": paths,
        "snapshots": snapshots,
        "current_snapshot": preset.current_snapshot() + 1,
        "knobs_on_snapshots": on_snapshots,
        "controllers": controllers,
    })
}

// --------------------------------------------------------------------- App ---

impl App {
    /// Start or stop the bridge as the setting says, take the requests that came, answer the ones waited too long.
    pub(super) fn poll_assistant(&mut self, ctx: &egui::Context) {
        let want = self.settings.assistant_live && self.screenshot.is_none();
        if want && self.assistant.rx.is_none() && self.assistant.failed.is_none() {
            match start(ctx.clone()) {
                Ok((rx, file)) => {
                    self.assistant.rx = Some(rx);
                    self.assistant.file = Some(file);
                    self.note(LogLevel::Info, "AI assistants can use the pedal through ToneStrand (Settings > Pedal).");
                }
                Err(e) => {
                    self.note(LogLevel::Bad, format!("The assistant link could not start: {e}"));
                    self.assistant.failed = Some(e);
                }
            }
        }
        if !want {
            self.assistant.failed = None;
            if self.assistant.rx.take().is_some() {
                self.stop_assistant();
                self.note(LogLevel::Info, "AI assistants can no longer use the pedal.");
            }
            return;
        }
        let requests: Vec<Request> = self.assistant.rx.as_ref().map(|rx| rx.try_iter().collect()).unwrap_or_default();
        for r in requests {
            self.assistant_request(r);
        }
        let now = Instant::now();
        let (late, keep): (Vec<Pending>, Vec<Pending>) =
            std::mem::take(&mut self.assistant.pending).into_iter().partition(|p| now - p.since > WAIT);
        self.assistant.pending = keep;
        for p in late {
            let why = if p.marker.is_none() { "nobody confirmed it in ToneStrand" } else { "the pedal did not finish in time" };
            let _ = p.reply.send(Err(why.into()));
        }
        if !self.assistant.pending.is_empty() {
            ctx.request_repaint_after(Duration::from_millis(250));
        }
    }

    /// Remove the bridge file and answer what was waiting (when the setting is turned off, or the program ends).
    pub(super) fn stop_assistant(&mut self) {
        if let Some(f) = self.assistant.file.take() {
            let _ = std::fs::remove_file(f);
        }
        for p in self.assistant.pending.drain(..) {
            let _ = p.reply.send(Err("ToneStrand's assistant access was turned off".into()));
        }
    }

    /// See an event on its way: the errors and messages belong to the oldest request waiting for the pedal.
    pub(super) fn assistant_observe(&mut self, e: &Event) {
        // Another preset loaded (here or on the pedal): the assistant's unsaved changes went with the one before.
        if let Event::Current(sl, idx, _) = e {
            if self.current.as_ref().is_some_and(|c| (c.0, c.1) != (*sl, *idx)) {
                self.assistant.edited_live = false;
            }
        }
        if let Event::Disconnected(why) | Event::Failed(why) = e {
            for p in self.assistant.pending.drain(..) {
                let _ = p.reply.send(Err(format!("the pedal disconnected: {why}")));
            }
            return;
        }
        let Some(p) = self.assistant.pending.iter_mut().find(|p| p.marker.is_some()) else { return };
        match e {
            Event::Error(m) => p.errors.push(m.clone()),
            Event::Refused { code, action } => p.errors.push(crate::device::refusal_message(*code, action, |_| "the effect".into())),
            Event::Info(m) | Event::Done(m) => p.notes.push(m.clone()),
            _ => {}
        }
    }

    /// A slot read for the assistant.
    pub(super) fn assistant_peeked(&mut self, setlist: i64, index: i64, blob: Option<Vec<u8>>) {
        if let Some(p) = self
            .assistant
            .pending
            .iter_mut()
            .find(|p| p.peeked.is_none() && matches!(p.then, Then::Slot { setlist: s, index: i, .. } if s == setlist && i == index))
        {
            p.peeked = Some(blob);
        }
    }

    /// The pedal has done everything sent before marker `id`: answer that request.
    pub(super) fn assistant_marker(&mut self, id: u64) {
        let Some(at) = self.assistant.pending.iter().position(|p| p.marker == Some(id)) else { return };
        let p = self.assistant.pending.remove(at);
        if p.errors.is_empty() && !p.fixes.is_empty() {
            if let Some(li) = self.live_index() {
                if let DocKind::Device { preset, .. } = &mut self.docs[li].kind {
                    let mut list = preset.controllers();
                    for f in &p.fixes {
                        if let Some(c) = list.iter_mut().find(|c| c.kind == 0 && c.wire == f.wire && c.cab == f.cab && c.index == f.index) {
                            if let Some(v) = &f.min {
                                c.min = v.clone();
                            }
                            if let Some(v) = &f.max {
                                c.max = v.clone();
                            }
                            if let Some(cc) = f.cc {
                                c.cc = cc;
                            }
                        }
                    }
                    preset.set_controllers(&list);
                }
            }
        }
        let result = if !p.errors.is_empty() {
            Err(p.errors.join("; "))
        } else {
            match p.then {
                Then::Done => Ok(json!({ "done": p.notes })),
                Then::Presets(sl) => self.assistant_presets_now(sl),
                Then::Live => self.assistant_live_now(false).map(|mut v| {
                    if !p.notes.is_empty() {
                        v.as_object_mut().expect("an object").insert("pedal_said".into(), json!(p.notes));
                    }
                    v
                }),
                Then::Slot { setlist, index, hlx, loaded } => match p.peeked {
                    Some(Some(blob)) => self.assistant_slot_summary(setlist, index, &blob, hlx).map(|mut v| {
                        // Reading a slot never loads it; if the pedal moved to another preset meanwhile, say so.
                        let now = self.current.as_ref().map(|c| (c.0, c.1));
                        if now != loaded {
                            v.as_object_mut().expect("an object").insert(
                                "note".into(),
                                json!(
                                    "the pedal changed which preset is loaded while this was read (someone or something else switched it)"
                                ),
                            );
                        }
                        v
                    }),
                    Some(None) => Err(format!("{} is empty", slot_label(index.max(0) as usize))),
                    None => Err("the pedal sent no preset".into()),
                },
            }
        };
        let _ = p.reply.send(result);
    }

    /// The confirm dialog with this text was answered (or sent without asking); an assistant's write waits for it.
    pub(super) fn assistant_confirmed(&mut self, text: &str, yes: bool) {
        let Some(at) = self.assistant.pending.iter().position(|p| p.marker.is_none() && p.asked.as_deref() == Some(text)) else { return };
        if yes {
            let id = self.next_marker();
            self.assistant.pending[at].marker = Some(id);
            self.send(Cmd::Marker(id));
        } else {
            let p = self.assistant.pending.remove(at);
            let _ = p.reply.send(Err("the person said no in ToneStrand's confirm dialog; nothing was written".into()));
        }
    }

    /// Why the bridge could not start, if it could not.
    pub(super) fn assistant_failed(&self) -> Option<String> {
        self.assistant.failed.clone()
    }

    fn next_marker(&mut self) -> u64 {
        self.assistant.next_marker += 1;
        self.assistant.next_marker
    }

    fn assistant_request(&mut self, r: Request) {
        let step = self.assistant_step(&r.op, &r.args);
        let asked = self.confirm.as_ref().map(|c| c.0.clone());
        let fixes = std::mem::take(&mut self.assistant.next_fixes);
        let pending = |then, marker, asked| Pending {
            marker,
            asked,
            reply: r.reply.clone(),
            then,
            errors: Vec::new(),
            notes: Vec::new(),
            peeked: None,
            since: Instant::now(),
            fixes: fixes.clone(),
        };
        match step {
            Step::Now(result) => {
                let _ = r.reply.send(result);
            }
            Step::Wait(then) => {
                let id = self.next_marker();
                self.assistant.pending.push(pending(then, Some(id), None));
                self.send(Cmd::Marker(id));
            }
            Step::Confirm(then) => self.assistant.pending.push(pending(then, None, asked)),
        }
    }

    // ----------------------------------------------------------- state ---

    fn live_index(&self) -> Option<usize> {
        self.docs.iter().position(|d| d.is_live())
    }

    fn assistant_live_now(&self, hlx: bool) -> Result<Json, String> {
        let cat = self.catalog.clone().ok_or("ToneStrand has no effects list")?;
        let i = self.live_index().ok_or("the loaded preset has not been read yet; try again in a moment")?;
        let DocKind::Device { preset, origin: Origin::Live { setlist, index } } = &self.docs[i].kind else {
            return Err("no live preset".into());
        };
        let mut v = device_summary(preset, &cat);
        let o = v.as_object_mut().expect("an object");
        o.insert("slot".into(), json!(slot_label((*index).max(0) as usize)));
        o.insert("setlist".into(), json!(setlist));
        o.insert("name".into(), json!(self.docs[i].name));
        if hlx {
            let (j, _) = preset.to_hlx(&cat, self.unit, &self.docs[i].name)?;
            o.insert("hlx".into(), j);
        }
        Ok(v)
    }

    fn assistant_slot_summary(&self, setlist: i64, index: i64, blob: &[u8], hlx: bool) -> Result<Json, String> {
        let cat = self.catalog.clone().ok_or("ToneStrand has no effects list")?;
        let preset = DevicePreset::parse(blob)?;
        let name =
            if setlist == self.setlist { self.presets.get(index.max(0) as usize).cloned().unwrap_or_default() } else { String::new() };
        let mut v = device_summary(&preset, &cat);
        let o = v.as_object_mut().expect("an object");
        o.insert("slot".into(), json!(slot_label(index.max(0) as usize)));
        o.insert("setlist".into(), json!(setlist));
        o.insert("name".into(), json!(name));
        if hlx {
            let (j, _) = preset.to_hlx(&cat, self.unit, &name)?;
            o.insert("hlx".into(), j);
        }
        Ok(v)
    }

    fn assistant_presets_now(&self, setlist: i64) -> Result<Json, String> {
        if setlist != self.setlist {
            return Err("the pedal did not send that setlist".into());
        }
        let loaded = self.current.as_ref().filter(|c| c.0 == setlist).map(|c| c.1);
        let list: Vec<Json> = self
            .presets
            .iter()
            .enumerate()
            .map(|(i, n)| json!({ "slot": slot_label(i), "name": n, "loaded": loaded == Some(i as i64) }))
            .collect();
        Ok(json!({ "setlist": setlist, "setlist_name": self.setlists.get(setlist.max(0) as usize), "presets": list }))
    }

    fn assistant_status(&self) -> Json {
        let loaded =
            self.current.as_ref().map(|(sl, idx, name)| json!({ "setlist": sl, "slot": slot_label((*idx).max(0) as usize), "name": name }));
        let setlists: Vec<Json> = self.setlists.iter().enumerate().map(|(i, n)| json!({ "setlist": i, "name": n })).collect();
        json!({
            "connected": self.connected.is_some() && self.link.is_some(),
            "pedal": self.connected,
            "unit": crate::units::unit_name(self.unit),
            "busy": self.busy,
            "setlists": setlists,
            "setlist_shown": self.setlist,
            "loaded": loaded,
            "presets_in_setlist_shown": self.presets.len(),
            "may_change_loaded_preset": self.settings.assistant_live,
            "may_store_in_slots": self.settings.assistant_writes,
            "asks_before_storing": self.settings.confirm_pedal,
        })
    }

    // ------------------------------------------------------------ ops ---

    fn connected_now(&self) -> Result<(), String> {
        if self.connected.is_none() || self.link.is_none() {
            return Err("ToneStrand is not connected to a pedal; connect it in the window first".into());
        }
        if self.long_op || self.tests.running {
            return Err("the pedal is busy with a backup, a restore or a test; try again when it has finished".into());
        }
        Ok(())
    }

    fn may_write(&self) -> Result<(), String> {
        if !self.settings.assistant_writes {
            return Err("storing presets on the pedal is turned off for assistants (Settings > Pedal > AI assistants)".into());
        }
        if self.confirm.is_some() || self.assistant.pending.iter().any(|p| p.marker.is_none()) {
            return Err("a question is already open in ToneStrand; answer it first".into());
        }
        Ok(())
    }

    fn setlist_arg(&self, a: &Json) -> i64 {
        a.get("setlist").and_then(Json::as_i64).unwrap_or(self.setlist).max(0)
    }

    fn slot_arg(&self, a: &Json, key: &str) -> Result<i64, String> {
        let label = arg_str(a, key)?;
        let i = parse_slot(label).ok_or_else(|| format!("\"{label}\" is not a slot like 12B"))?;
        if self.setlist_arg(a) == self.setlist && !self.presets.is_empty() && i as usize >= self.presets.len() {
            return Err(format!("the pedal has slots {} to {}", slot_label(0), slot_label(self.presets.len() - 1)));
        }
        Ok(i)
    }

    /// Put up the confirm dialog for an assistant's write (or send it at once when the person asked not to be asked).
    fn confirm_write(&mut self, text: String, cmd: Cmd, then: Then) -> Step {
        self.note(LogLevel::Info, format!("An AI assistant asks: {}", text.lines().next().unwrap_or_default()));
        self.confirm = Some((format!("An AI assistant asks:\n\n{text}"), cmd));
        Step::Confirm(then)
    }

    fn assistant_step(&mut self, op: &str, a: &Json) -> Step {
        match self.assistant_op(op, a) {
            Ok(step) => step,
            Err(e) => Step::Now(Err(e)),
        }
    }

    fn assistant_op(&mut self, op: &str, a: &Json) -> Result<Step, String> {
        let hlx = a.get("hlx").and_then(Json::as_bool).unwrap_or(false);
        match op {
            "status" => Ok(Step::Now(Ok(self.assistant_status()))),
            "presets" => {
                self.connected_now()?;
                let sl = self.setlist_arg(a);
                if sl == self.setlist && !self.presets.is_empty() {
                    return Ok(Step::Now(self.assistant_presets_now(sl)));
                }
                self.setlist_asked = Some(sl);
                self.send(Cmd::Presets(sl));
                Ok(Step::Wait(Then::Presets(sl)))
            }
            "read" => {
                if a.get("slot").is_none() {
                    return Ok(Step::Now(self.assistant_live_now(hlx)));
                }
                self.connected_now()?;
                let (sl, index) = (self.setlist_arg(a), self.slot_arg(a, "slot")?);
                let loaded = self.current.as_ref().map(|c| (c.0, c.1));
                self.send(Cmd::FetchSlot { setlist: sl, index, purpose: Purpose::Peek });
                Ok(Step::Wait(Then::Slot { setlist: sl, index, hlx, loaded }))
            }
            "load" => {
                self.connected_now()?;
                self.unsaved_guard(a)?;
                let (sl, index) = (self.setlist_arg(a), self.slot_arg(a, "slot")?);
                self.assistant.edited_live = false;
                self.note(LogLevel::Info, format!("An AI assistant loads {}", slot_label(index as usize)));
                self.send(Cmd::Select(sl, index));
                Ok(Step::Wait(Then::Live))
            }
            "set" => {
                self.connected_now()?;
                self.assistant_set(a)?;
                self.assistant.edited_live = true;
                Ok(Step::Wait(Then::Live))
            }
            "block" => {
                self.connected_now()?;
                self.assistant_block(a)?;
                self.assistant.edited_live = true;
                Ok(Step::Wait(Then::Live))
            }
            "snapshot" => {
                self.connected_now()?;
                let i = self.live_snapshot_arg(a)?;
                match a.get("name").and_then(Json::as_str) {
                    Some(name) => {
                        let li = self.live_index().ok_or("no live preset")?;
                        if let DocKind::Device { preset, .. } = &mut self.docs[li].kind {
                            preset.set_snapshot_name(i, name);
                        }
                        self.send(Cmd::RenameSnapshot { index: i as i64, name: name.to_owned() });
                    }
                    None => self.send(Cmd::Snapshot(i as i64)),
                }
                Ok(Step::Wait(Then::Live))
            }
            "audition" => {
                self.connected_now()?;
                self.unsaved_guard(a)?;
                let cmd = self.preset_payload(a)?;
                self.assistant.edited_live = true;
                self.note(LogLevel::Info, "An AI assistant put a preset on the pedal to try (not stored)");
                self.send(match cmd {
                    Payload::Hlx(json, cat) => Cmd::AuditionHlx { json, cat },
                    Payload::Doc(doc) => Cmd::AuditionDoc { doc },
                });
                Ok(Step::Wait(Then::Live))
            }
            "save" => {
                self.connected_now()?;
                self.may_write()?;
                let (sl, index, name) = self.current.clone().ok_or("no preset is loaded")?;
                let name = a.get("name").and_then(Json::as_str).map(str::to_owned).unwrap_or(name);
                let cmd = Cmd::SaveCurrent { setlist: sl, index, name: name.clone(), backup: self.backup_dir() };
                self.assistant.edited_live = false;
                let text = format!(
                    "Save the loaded preset into {} as \"{name}\"? What the slot holds now is backed up first.",
                    slot_label(index.max(0) as usize)
                );
                Ok(self.confirm_write(text, cmd, Then::Done))
            }
            "write" => {
                self.connected_now()?;
                self.may_write()?;
                let (sl, index) = (self.setlist_arg(a), self.slot_arg(a, "slot")?);
                let now = if sl == self.setlist { self.presets.get(index as usize).cloned().unwrap_or_default() } else { String::new() };
                let backup = self.backup_dir();
                let (cmd, name) = match self.preset_payload(a)? {
                    Payload::Hlx(json, cat) => {
                        let name = a.get("name").and_then(Json::as_str).map(str::to_owned).unwrap_or_else(|| crate::hlx::name(&json));
                        (Cmd::WriteHlx { setlist: sl, index, name: name.clone(), json, cat, backup }, name)
                    }
                    Payload::Doc(doc) => {
                        let name = arg_str(a, "name")?.to_owned();
                        (Cmd::WriteSlot { setlist: sl, index, name: name.clone(), doc, backup }, name)
                    }
                };
                let text = format!(
                    "Write \"{name}\" into {} (now \"{now}\")? The slot's current preset is backed up first.",
                    slot_label(index as usize)
                );
                Ok(self.confirm_write(text, cmd, Then::Done))
            }
            "rename" => {
                self.connected_now()?;
                self.may_write()?;
                let (sl, index) = (self.setlist_arg(a), self.slot_arg(a, "slot")?);
                let name = arg_str(a, "name")?.to_owned();
                let text = format!("Rename {} to \"{name}\"?", slot_label(index as usize));
                Ok(self.confirm_write(text, Cmd::Rename { setlist: sl, index, name }, Then::Done))
            }
            "slots" => {
                self.connected_now()?;
                self.may_write()?;
                let sl = self.setlist_arg(a);
                let (from, to) = (self.slot_arg(a, "from")?, self.slot_arg(a, "to")?);
                let (op, verb) = match arg_str(a, "op")? {
                    "copy" => (crate::device::SlotOp::Copy, "Copy"),
                    "move" => (crate::device::SlotOp::Move, "Move"),
                    "swap" => (crate::device::SlotOp::Swap, "Swap"),
                    other => return Err(format!("\"op\" is copy, move or swap, not {other}")),
                };
                let text = format!(
                    "{verb} {} and {}? Each slot that changes is backed up first.",
                    slot_label(from as usize),
                    slot_label(to as usize)
                );
                Ok(self.confirm_write(text, Cmd::SlotOp { setlist: sl, from, to, op, backup: self.backup_dir() }, Then::Done))
            }
            other => Err(format!("unknown request {other}")),
        }
    }

    /// Loading a preset, or trying a file in the loaded one's place, throws away the loaded preset's unsaved changes: refused
    /// when the assistant made some, unless it says `discard_changes`.
    fn unsaved_guard(&self, a: &Json) -> Result<(), String> {
        if self.assistant.edited_live && !a.get("discard_changes").and_then(Json::as_bool).unwrap_or(false) {
            return Err("the loaded preset has changes made here that are not saved, and this would throw them away: save them first \
                        (pedal_save) or pass discard_changes: true"
                .into());
        }
        Ok(())
    }

    fn live_snapshot_arg(&self, a: &Json) -> Result<usize, String> {
        let li = self.live_index().ok_or("no live preset")?;
        let DocKind::Device { preset, .. } = &self.docs[li].kind else { return Err("no live preset".into()) };
        let names = preset.snapshot_names();
        let i = match a.get("snapshot") {
            Some(Json::Number(n)) => n.as_u64().and_then(|n| (n as usize).checked_sub(1)),
            Some(Json::String(s)) => names.iter().position(|n| n.trim().eq_ignore_ascii_case(s.trim())),
            _ => None,
        };
        i.filter(|i| *i < names.len())
            .ok_or_else(|| format!("snapshot is a number from 1 to {} or a name ({})", names.len(), names.join(", ")))
    }

    /// The preset an audition or write carries: .hlx JSON (converted to this unit when made for another), or a pedal
    /// document in hex.
    fn preset_payload(&self, a: &Json) -> Result<Payload, String> {
        let cat = self.catalog.clone().ok_or("ToneStrand has no effects list")?;
        if let Some(h) = a.get("doc_hex").and_then(Json::as_str) {
            let doc = unhex(h).ok_or("doc_hex is not hex")?;
            DevicePreset::parse(&doc)?;
            return Ok(Payload::Doc(doc));
        }
        let mut json = a.get("preset").cloned().ok_or("\"preset\" (.hlx JSON) or \"doc_hex\" is required")?;
        if crate::snapshots::device(&json) != self.unit {
            crate::units::convert(&mut json, self.unit, Some(&cat))
                .map_err(|why| format!("it doesn't fit the {}: {}", crate::units::unit_name(self.unit), why.join("; ")))?;
        }
        Ok(Payload::Hlx(json, cat))
    }

    /// The live block at `path` / `position` (from 1), with the live tab's index.
    fn live_slot(&self, a: &Json) -> Result<(usize, crate::devpreset::SlotView), String> {
        let li = self.live_index().ok_or("the loaded preset has not been read yet")?;
        let DocKind::Device { preset, .. } = &self.docs[li].kind else { return Err("no live preset".into()) };
        let path = a.get("path").and_then(Json::as_i64).unwrap_or(1) - 1;
        let position = a.get("position").and_then(Json::as_i64).ok_or("\"position\" (from 1) is required")? - 1;
        let s = preset
            .slots()
            .into_iter()
            .find(|s| s.path == path && s.position as i64 == position)
            .ok_or_else(|| format!("the loaded preset has no place {}.{}", path + 1, position + 1))?;
        Ok((li, s))
    }

    /// Knobs and on/off of a live block, as the editor would change them (and on snapshots first when asked).
    fn assistant_set(&mut self, a: &Json) -> Result<(), String> {
        let cat = self.catalog.clone().ok_or("ToneStrand has no effects list")?;
        let (li, s) = self.live_slot(a)?;
        if s.kind != Kind::Block {
            return Err(format!("place {}.{} holds no effect", s.path + 1, s.position + 1));
        }
        let per_snapshot = a.get("per_snapshot").and_then(Json::as_bool).unwrap_or(false);
        let wire = s.wire_block();
        let mut cmds: Vec<Cmd> = Vec::new();
        let mut onto_snapshots: Vec<i64> = Vec::new();
        let mut knob_cmds: Vec<Cmd> = Vec::new();
        let DocKind::Device { preset, .. } = &mut self.docs[li].kind else { return Err("no live preset".into()) };
        if let Some(on) = a.get("on").and_then(Json::as_bool) {
            preset.set_enabled(s.path, s.position, on);
            cmds.push(Cmd::SetEnabled { block: wire, enabled: on });
        }
        for (key, cab) in [("knobs", false), ("cab_knobs", true)] {
            let Some(map) = a.get(key).and_then(Json::as_object) else { continue };
            let model = if cab { s.paired.ok_or("this block has no cab of its own")? } else { s.model.ok_or("no effect here")? };
            let values = if cab { preset.paired_values(s.path, s.position) } else { s.values.clone() };
            for (name, v) in map {
                let k = crate::mcp::norm(name);
                let found = (0..values.len())
                    .map(|i| (i, cat.param(model, i)))
                    .find(|(_, (n, m))| crate::mcp::norm(n) == k || m.as_ref().is_some_and(|m| crate::mcp::norm(&m.id) == k));
                let Some((vi, (kname, meta))) = found else {
                    let names: Vec<String> = (0..values.len()).map(|i| cat.param(model, i).0).collect();
                    return Err(format!("{} has no knob \"{name}\"; its knobs are {}", cat.model_name(model), names.join(", ")));
                };
                let raw = crate::mcp::raw_value(meta.as_ref(), v).ok_or_else(|| format!("{kname}: {v} is not a value it takes"))?;
                let old = values.get(vi).cloned().unwrap_or(Value::Nil);
                let hidden = cat.is_hidden_value(model, vi);
                if per_snapshot && !cab && !hidden && !matches!(old, Value::Bool(_)) {
                    if let Some(m) = &meta {
                        if preset.put_on_snapshots(wire, vi, typed(&old, m.min), typed(&old, m.max)) {
                            onto_snapshots.push(vi as i64);
                        }
                    }
                }
                let new = typed(&old, raw);
                if cab {
                    preset.set_paired_value(s.path, s.position, vi, new);
                } else {
                    preset.set_value(s.path, s.position, vi, new);
                }
                // What the document now holds, in its own type, goes to the pedal (as the knob does).
                let value = if cab {
                    preset.paired_values(s.path, s.position).get(vi).cloned()
                } else {
                    preset.slot_at(s.global).and_then(|x| x.values.get(vi).cloned())
                }
                .unwrap_or(Value::Nil);
                knob_cmds.push(if hidden {
                    Cmd::SetHidden { block: wire, cab, index: vi as i64, value }
                } else {
                    Cmd::SetParam { block: wire, path: cab as i64, index: vi as i64, value }
                });
            }
        }
        if !onto_snapshots.is_empty() {
            let controller = crate::snapshots::family_of_device(preset.guess_device()).snapshots_ctrl;
            cmds.push(Cmd::SnapshotKnobs { block: wire, controller, indices: onto_snapshots });
        }
        cmds.extend(knob_cmds);
        let fam = crate::snapshots::family_of_device(preset.guess_device());
        // The block's on/off on a footswitch (0 none), as the block panel's footswitch choice does.
        if let Some(fs) = a.get("footswitch").and_then(Json::as_i64) {
            if !(0..=fam.fs_count).contains(&fs) {
                return Err(format!("footswitch is 1 to {} (0 takes it off)", fam.fs_count));
            }
            let current = preset.block_footswitch(wire);
            let label = s.model.map(|m| cat.model_name(m)).unwrap_or_default();
            preset.set_block_footswitch(wire, (fs > 0).then_some(fs as usize), &label, s.enabled.unwrap_or(true));
            if let Some(old) = current {
                cmds.push(Cmd::UnassignFootswitch { block: wire, fs: old as i64 });
            }
            if fs > 0 {
                cmds.push(Cmd::AssignFootswitch { block: wire, fs });
            }
        }
        // The block's on/off on a MIDI CC (the pedal has no request of its own for it: the edit buffer is rewritten).
        if let Some(v) = a.get("on_off_cc") {
            let cc = match v {
                Json::Number(n) => Some(n.as_i64().filter(|n| (0..=127).contains(n)).ok_or("on_off_cc is 0 to 127, or \"none\"")?),
                Json::String(t) if matches!(t.trim().to_ascii_lowercase().as_str(), "none" | "off") => None,
                _ => return Err("on_off_cc is 0 to 127, or \"none\"".into()),
            };
            cmds.push(Cmd::SetBlockCc { block: wire, cc });
        }
        // A knob on an expression pedal, a footswitch or a MIDI CC, with its range, as the Controllers card does.
        if let Some(c) = a.get("controller") {
            let cab = c.get("cab").and_then(Json::as_bool).unwrap_or(false);
            let model = if cab { s.paired.ok_or("this block has no cab of its own")? } else { s.model.ok_or("no effect here")? };
            let values = if cab { preset.paired_values(s.path, s.position) } else { s.values.clone() };
            let name = c.get("knob").and_then(Json::as_str).ok_or("controller needs \"knob\"")?;
            let k = crate::mcp::norm(name);
            let (vi, meta) = (0..values.len())
                .map(|i| (i, cat.param(model, i)))
                .find(|(_, (n, m))| crate::mcp::norm(n) == k || m.as_ref().is_some_and(|m| crate::mcp::norm(&m.id) == k))
                .map(|(i, (_, m))| (i, m))
                .ok_or_else(|| format!("{} has no knob \"{name}\"", cat.model_name(model)))?;
            let source = c.get("source").and_then(Json::as_str).ok_or("controller needs \"source\": EXP 1, FS 3, MIDI CC 11 or none")?;
            let existing = preset.controllers().into_iter().find(|x| x.kind == 0 && x.wire == wire && x.index == vi && x.cab == cab);
            match parse_source(source, fam)? {
                None => {
                    if existing.is_none() {
                        return Err(format!("{name} is on no controller"));
                    }
                    cmds.push(Cmd::UnassignController { block: wire, cab, index: vi as i64 });
                }
                Some((code, cc)) => {
                    if existing.as_ref().is_some_and(|x| x.controller != code) {
                        cmds.push(Cmd::UnassignController { block: wire, cab, index: vi as i64 });
                    }
                    if existing.as_ref().is_none_or(|x| x.controller != code) {
                        let first_cc = if code == fam.midi_ctrl { 1 } else { 4 };
                        cmds.push(Cmd::AssignController { block: wire, cab, index: vi as i64, controller: code, cc: first_cc });
                    }
                    let old = values.get(vi).cloned().unwrap_or(Value::F32(0.0));
                    let bound = |key: &str| -> Result<Option<Value>, String> {
                        match c.get(key) {
                            None => Ok(None),
                            Some(v) => crate::mcp::raw_value(meta.as_ref(), v)
                                .map(|raw| Some(typed(&old, raw)))
                                .ok_or_else(|| format!("{name}: {v} is not a value it takes")),
                        }
                    };
                    let (min, max) = (bound("from")?, bound("to")?);
                    if let Some(v) = &min {
                        cmds.push(Cmd::ControllerBound { max: false, block: wire, cab, index: vi as i64, value: v.clone() });
                    }
                    if let Some(v) = &max {
                        cmds.push(Cmd::ControllerBound { max: true, block: wire, cab, index: vi as i64, value: v.clone() });
                    }
                    if let Some(cc) = cc {
                        cmds.push(Cmd::ControllerCc { block: wire, cab, index: vi as i64, cc });
                    }
                    self.assistant.next_fixes.push(CtlFix { wire, cab, index: vi, min, max, cc });
                }
            }
        }
        if cmds.is_empty() {
            return Err("nothing to change: give \"on\", \"knobs\", \"cab_knobs\", \"footswitch\", \"controller\" or \"on_off_cc\"".into());
        }
        self.docs[li].dirty = true;
        for c in cmds {
            self.send(c);
        }
        Ok(())
    }

    /// Put an effect into a place of the live preset, take one out, or change it, as the effect picker would.
    fn assistant_block(&mut self, a: &Json) -> Result<(), String> {
        let cat = self.catalog.clone().ok_or("ToneStrand has no effects list")?;
        let (li, s) = self.live_slot(a)?;
        let wire = s.wire_block();
        let op = arg_str(a, "op")?;
        let DocKind::Device { preset, .. } = &mut self.docs[li].kind else { return Err("no live preset".into()) };
        let cmd = match op {
            "remove" => {
                if s.kind != Kind::Block {
                    return Err("there is no effect there".into());
                }
                preset.clear_slot(s.path, s.position);
                Cmd::ClearBlock { block: wire }
            }
            "add" | "replace" => {
                let replacing = s.kind == Kind::Block;
                if op == "add" && s.kind != Kind::Empty {
                    return Err(format!("place {}.{} is not free; use replace", s.path + 1, s.position + 1));
                }
                if op == "replace" && !replacing {
                    return Err("there is no effect there to replace; use add".into());
                }
                let id = arg_str(a, "effect")?;
                let model =
                    cat.number_of_symbol(id).ok_or_else(|| format!("no effect with the id {id}; use the id from search_effects"))?;
                let category = cat.category_name(model);
                if !cat.allowed_on(id, self.unit) {
                    return Err(format!("{} can't run on the {}", cat.model_name(model), crate::units::unit_name(self.unit)));
                }
                let cab = match a.get("cab").and_then(Json::as_str) {
                    Some(c) if c.eq_ignore_ascii_case("none") => None,
                    Some(c) => Some(
                        cat.number_of_symbol(c).filter(|n| cat.category_name(*n) == "Cab").ok_or_else(|| format!("{c} is not a cab id"))?,
                    ),
                    None if category == "Amp" => cat.paired_cab(model),
                    None => None,
                };
                if cab.is_some() && category != "Amp" {
                    return Err("only an amp carries a cab".into());
                }
                let old_looper = s.model.is_some_and(|m| cat.kind_code(m) == 22);
                let new_looper = cat.kind_code(model) == 22;
                let same_pairing = s.paired.is_some() == cab.is_some();
                let cmd = if replacing && same_pairing && !old_looper && !new_looper {
                    Cmd::SetModel { block: wire, model, paired: cab }
                } else if replacing {
                    Cmd::ReplaceBlock { block: wire, slot: crate::devpreset::block_slot(&cat, model, cab, true, false) }
                } else {
                    Cmd::AddBlock { block: wire, body: crate::devpreset::block_slot(&cat, model, cab, true, false) }
                };
                if replacing && s.model != Some(model) {
                    preset.drop_knob_controllers(wire);
                }
                preset.place_model(&cat, s.path, s.position, model, cab);
                cmd
            }
            other => return Err(format!("\"op\" is add, replace or remove, not {other}")),
        };
        self.docs[li].dirty = true;
        self.note(LogLevel::Info, format!("An AI assistant changed place {}.{} of the loaded preset", s.path + 1, s.position + 1));
        self.send(cmd);
        Ok(())
    }
}

enum Payload {
    Hlx(serde_json::Value, Arc<Catalog>),
    Doc(Vec<u8>),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slots_tokens_and_hex_read_as_meant() {
        assert_eq!(parse_slot("01A"), Some(0));
        assert_eq!(parse_slot("12b"), Some(34));
        assert_eq!(parse_slot("3C"), Some(8));
        assert_eq!(parse_slot("0A"), None);
        assert_eq!(parse_slot("12D"), None);
        assert_eq!(parse_slot(""), None);
        assert!(same_token("abc", "abc"));
        assert!(!same_token("abc", "abd"));
        assert!(!same_token("abc", "ab"));
        assert_eq!(unhex(&crate::mcp::hex(&[0, 15, 255])), Some(vec![0, 15, 255]));
        assert_eq!(unhex("abc"), None);
        assert_eq!(unhex("zz"), None);
    }

    #[test]
    fn a_bridge_request_with_the_wrong_token_is_refused_and_never_reaches_the_window() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let (tx, rx) = channel();
        let ctx = egui::Context::default();
        std::thread::spawn(move || {
            let (s, _) = listener.accept().unwrap();
            serve_one(s, "right", &tx, &ctx);
        });
        let mut c = TcpStream::connect(("127.0.0.1", port)).unwrap();
        writeln!(c, "{}", json!({ "token": "wrong", "op": "status" })).unwrap();
        let mut answer = String::new();
        BufReader::new(&c).read_line(&mut answer).unwrap();
        let v: Json = serde_json::from_str(&answer).unwrap();
        assert_eq!(v["ok"], false);
        assert_eq!(v["error"], "wrong token");
        assert!(rx.try_recv().is_err(), "nothing was handed to the window");
    }

    // ------------------------------------------------- the window's side ---

    /// A window connected to a pretend pedal whose loaded preset holds a Scream 808 and a free place; the commands it
    /// sends.
    fn connected() -> (App, Receiver<Cmd>, Arc<Catalog>) {
        use crate::devpreset::{block_slot, key};
        let (tx, rx) = channel();
        let library = std::env::temp_dir().join("tonestrand-assistant-tests-never-created");
        let mut app = App::bare(Settings::default(), egui::Context::default(), tx, rx, library);
        let (_, pack) = crate::catalog::builtin().expect("a built-in catalog");
        let cat = Arc::new(Catalog::from_pack(pack).unwrap());
        let ts = cat.number_of_symbol("HD2_DistScream808Mono").unwrap();
        let empty = Value::map(vec![(key::KIND, Value::int(8)), (key::BODY, Value::Nil)]);
        let preset = DevicePreset::path_for_tests(vec![block_slot(&cat, ts, None, true, true), empty]);
        let (link, cmds) = crate::device::Link::for_tests();
        app.link = Some(link);
        app.connected = Some("HX Stomp".into());
        app.catalog = Some(cat.clone());
        app.settings.assistant_live = true;
        app.presets = vec!["Clean".into(), "Lead".into(), "Spare".into()];
        app.current = Some((0, 0, "Clean".into()));
        app.docs.push(Doc {
            id: next_doc_id(),
            title: "Live".into(),
            name: "Clean".into(),
            path: None,
            kind: DocKind::Device { preset, origin: Origin::Live { setlist: 0, index: 0 } },
            dirty: false,
            selected: None,
            example: false,
            undo: Vec::new(),
            redo: Vec::new(),
            last_edit: None,
            snap: None,
        });
        (app, cmds, cat)
    }

    fn ask(app: &mut App, op: &str, args: Json) -> Receiver<Result<Json, String>> {
        let (reply, answer) = channel();
        app.assistant_request(Request { op: op.into(), args, reply });
        answer
    }

    fn marker_sent(cmds: &Receiver<Cmd>) -> (Vec<Cmd>, u64) {
        let sent: Vec<Cmd> = cmds.try_iter().collect();
        let id = sent.iter().find_map(|c| if let Cmd::Marker(id) = c { Some(*id) } else { None }).expect("a marker after the commands");
        assert!(matches!(sent.last(), Some(Cmd::Marker(_))), "the marker goes last");
        (sent, id)
    }

    #[test]
    fn a_knob_change_goes_to_the_pedal_and_is_answered_once_the_pedal_has_done_it() {
        let (mut app, cmds, _) = connected();
        let answer = ask(&mut app, "set", json!({ "position": 1, "knobs": { "Gain": 1.5 } }));
        assert!(answer.try_recv().is_err(), "no answer before the pedal has done it");
        let (sent, id) = marker_sent(&cmds);
        assert!(matches!(&sent[0], Cmd::SetParam { block: 0, path: 0, index: 0, value } if (value.as_f64().unwrap() - 0.15).abs() < 1e-6));
        app.on_event(Event::Marker(id));
        let live = answer.try_recv().unwrap().unwrap();
        assert_eq!(live["paths"][0]["blocks"][0]["knobs"]["Gain"], "1.5", "{live}");
        assert_eq!(live["paths"][0]["free_positions"], json!([2]));
        assert!(app.docs[0].dirty, "the live tab shows the change");
    }

    #[test]
    fn what_the_pedal_says_went_wrong_is_the_answer() {
        let (mut app, cmds, _) = connected();
        let answer = ask(&mut app, "set", json!({ "position": 1, "on": false }));
        let (_, id) = marker_sent(&cmds);
        app.on_event(Event::Error("the pedal has no such block".into()));
        app.on_event(Event::Marker(id));
        assert_eq!(answer.try_recv().unwrap(), Err("the pedal has no such block".into()));
    }

    #[test]
    fn effects_are_added_into_free_places_and_bad_requests_send_nothing() {
        let (mut app, cmds, _) = connected();
        let answer = ask(&mut app, "block", json!({ "op": "add", "position": 2, "effect": "HD2_DelaySimpleDelayMono" }));
        let (sent, _) = marker_sent(&cmds);
        assert!(matches!(sent[0], Cmd::AddBlock { block: 1, .. }));
        assert!(answer.try_recv().is_err());
        for (op, args) in [
            ("block", json!({ "op": "add", "position": 1, "effect": "HD2_DelaySimpleDelayMono" })),
            ("set", json!({ "position": 1, "knobs": { "Fuzz": 3 } })),
            ("set", json!({ "position": 9, "on": true })),
            ("load", json!({ "slot": "9C" })),
        ] {
            let a = ask(&mut app, op, args);
            assert!(a.try_recv().unwrap().is_err(), "{op} is refused");
        }
        assert!(cmds.try_iter().next().is_none(), "nothing was sent for them");
    }

    #[test]
    fn storing_needs_its_own_setting_and_the_persons_yes() {
        let (mut app, cmds, _) = connected();
        let first = ask(&mut app, "rename", json!({ "slot": "01C", "name": "Spare 2" }));
        assert!(first.try_recv().unwrap().unwrap_err().contains("turned off"));
        app.settings.assistant_writes = true;
        // The person says no: nothing is sent.
        let no = ask(&mut app, "rename", json!({ "slot": "01C", "name": "Spare 2" }));
        let (text, _) = app.confirm.take().expect("ToneStrand asks first");
        assert!(text.starts_with("An AI assistant asks"));
        app.assistant_confirmed(&text, false);
        assert!(no.try_recv().unwrap().unwrap_err().contains("said no"));
        assert!(cmds.try_iter().next().is_none());
        // The person says yes: the rename, then the marker.
        let yes = ask(&mut app, "rename", json!({ "slot": "01C", "name": "Spare 2" }));
        let (text, cmd) = app.confirm.take().unwrap();
        app.send(cmd);
        app.assistant_confirmed(&text, true);
        let (sent, id) = marker_sent(&cmds);
        assert!(matches!(&sent[0], Cmd::Rename { index: 2, name, .. } if name == "Spare 2"));
        app.on_event(Event::Done("Renamed".into()));
        app.on_event(Event::Marker(id));
        assert_eq!(yes.try_recv().unwrap().unwrap()["done"], json!(["Renamed"]));
    }

    #[test]
    fn a_disconnect_answers_everything_waiting() {
        let (mut app, _cmds, _) = connected();
        let answer = ask(&mut app, "snapshot", json!({ "snapshot": 1 }));
        // This preset has no snapshots: refused at once.
        assert!(answer.try_recv().unwrap().is_err());
        let answer = ask(&mut app, "set", json!({ "position": 1, "on": true }));
        app.on_event(Event::Disconnected("cable out".into()));
        assert!(answer.try_recv().unwrap().unwrap_err().contains("cable out"));
    }

    #[test]
    fn nothing_is_done_without_a_pedal() {
        let (mut app, cmds, _) = connected();
        app.link = None;
        app.connected = None;
        let status = ask(&mut app, "status", json!({})).try_recv().unwrap().unwrap();
        assert_eq!(status["connected"], false);
        assert!(ask(&mut app, "set", json!({ "position": 1, "on": true })).try_recv().unwrap().is_err());
        assert!(cmds.try_iter().next().is_none());
    }

    #[test]
    fn a_pedal_presets_controllers_say_what_each_pedal_and_cc_moves() {
        use crate::devpreset::Ctl;
        let (mut app, _cmds, cat) = connected();
        let DocKind::Device { preset, .. } = &mut app.docs[0].kind else { unreachable!() };
        let fam = crate::snapshots::family_of_device(preset.guess_device());
        // A pedal's document has a table of assignments, one row per controller number: the made-up one needs it too.
        let rows = Value::Array(vec![Value::Array(Vec::new(), crate::msgpack::AUTO); 32], crate::msgpack::AUTO);
        if let Value::Map(pairs, _) = &mut preset.tone {
            match pairs.iter_mut().find(|(k, _)| k.as_i64() == Some(4)) {
                Some((_, v)) => *v = rows,
                None => pairs.push((Value::int(4), rows)),
            }
        }
        let mut exp = Ctl::knob(1, 0, 0);
        (exp.min, exp.max) = (Value::F32(0.0), Value::F32(1.0));
        let mut midi = Ctl::knob(fam.midi_ctrl, 0, 2);
        (midi.min, midi.max, midi.cc) = (Value::F32(0.2), Value::F32(0.8), 11);
        preset.set_controllers(&[exp, midi]);
        let v = device_summary(preset, &cat);
        let c = v["controllers"].as_array().unwrap();
        assert_eq!(c.len(), 2, "{v}");
        assert_eq!(c[0]["source"], "EXP 1");
        assert_eq!(c[0]["moves"], "1.1 Scream 808 / Gain");
        assert_eq!((c[0]["from"].as_str(), c[0]["to"].as_str()), (Some("0.0"), Some("10.0")));
        assert_eq!(c[1]["source"], "MIDI CC 11");
        assert_eq!(c[1]["moves"], "1.1 Scream 808 / Level");
    }

    #[test]
    fn controllers_are_named_as_people_say_them() {
        let fam = crate::snapshots::family_of_device(2162694);
        assert_eq!(parse_source("EXP 1", fam), Ok(Some((1, None))));
        assert_eq!(parse_source("expression 2", fam), Ok(Some((2, None))));
        assert_eq!(parse_source("MIDI CC 11", fam), Ok(Some((fam.midi_ctrl, Some(11)))));
        assert_eq!(parse_source("cc 4", fam), Ok(Some((fam.midi_ctrl, Some(4)))));
        assert_eq!(parse_source("FS 3", fam), Ok(Some((fam.fs_first + 2, None))));
        assert_eq!(parse_source("none", fam), Ok(None));
        assert!(parse_source("EXP 9", fam).is_err());
        assert!(parse_source("CC 200", fam).is_err());
        assert!(parse_source("pedal", fam).is_err());
    }

    #[test]
    fn a_blocks_footswitch_and_a_knobs_controller_go_to_the_pedal_as_the_editor_sends_them() {
        let (mut app, cmds, _) = connected();
        let _ = ask(&mut app, "set", json!({ "position": 1, "footswitch": 2 }));
        let (sent, _) = marker_sent(&cmds);
        assert!(matches!(sent[0], Cmd::AssignFootswitch { block: 0, fs: 2 }), "a free switch: no unassign first");
        let _ = ask(
            &mut app,
            "set",
            json!({ "position": 1, "controller": { "knob": "Gain", "source": "MIDI CC 11", "from": 2, "to": "8.0" } }),
        );
        let (sent, _) = marker_sent(&cmds);
        let fam = crate::snapshots::family_of_device(2162694);
        assert!(
            matches!(sent[0], Cmd::AssignController { block: 0, cab: false, index: 0, controller, cc: 1 } if controller == fam.midi_ctrl)
        );
        assert!(
            matches!(&sent[1], Cmd::ControllerBound { max: false, index: 0, value, .. } if (value.as_f64().unwrap() - 0.2).abs() < 1e-6)
        );
        assert!(
            matches!(&sent[2], Cmd::ControllerBound { max: true, index: 0, value, .. } if (value.as_f64().unwrap() - 0.8).abs() < 1e-6)
        );
        assert!(matches!(sent[3], Cmd::ControllerCc { index: 0, cc: 11, .. }));
        for bad in [
            json!({ "knob": "Fuzz", "source": "EXP 1" }),
            json!({ "knob": "Gain", "source": "EXP 7" }),
            json!({ "knob": "Gain", "source": "none" }),
        ] {
            assert!(ask(&mut app, "set", json!({ "position": 1, "controller": bad })).try_recv().unwrap().is_err(), "{bad}");
        }
        assert!(cmds.try_iter().next().is_none(), "nothing sent for those");
    }

    #[test]
    fn loading_another_preset_over_unsaved_changes_must_be_meant() {
        let (mut app, cmds, _) = connected();
        let _ = ask(&mut app, "set", json!({ "position": 1, "on": false }));
        let _ = marker_sent(&cmds);
        let refused = ask(&mut app, "load", json!({ "slot": "01B" })).try_recv().unwrap();
        assert!(refused.unwrap_err().contains("discard_changes"));
        assert!(ask(&mut app, "audition", json!({ "preset": crate::hlx::blank_for("x", 2162694) })).try_recv().unwrap().is_err());
        assert!(cmds.try_iter().next().is_none(), "nothing was loaded");
        let _ = ask(&mut app, "load", json!({ "slot": "01B", "discard_changes": true }));
        let (sent, _) = marker_sent(&cmds);
        assert!(matches!(sent[0], Cmd::Select(0, 1)));
        // Loading clears it: the next load needs no promise.
        let _ = ask(&mut app, "load", json!({ "slot": "01C" }));
        assert!(matches!(marker_sent(&cmds).0[0], Cmd::Select(0, 2)));
    }

    #[test]
    fn another_preset_loaded_on_the_pedal_takes_the_unsaved_changes_with_it() {
        let (mut app, cmds, _) = connected();
        let _ = ask(&mut app, "set", json!({ "position": 1, "on": false }));
        let _ = marker_sent(&cmds);
        app.on_event(Event::Current(0, 2, "Spare".into()));
        let _ = ask(&mut app, "load", json!({ "slot": "01A" }));
        assert!(matches!(marker_sent(&cmds).0[0], Cmd::Select(0, 0)));
    }

    #[test]
    fn a_blocks_on_off_goes_on_a_midi_cc_through_the_edit_buffer() {
        let (mut app, cmds, _) = connected();
        let _ = ask(&mut app, "set", json!({ "position": 1, "on_off_cc": 102 }));
        assert!(matches!(marker_sent(&cmds).0[0], Cmd::SetBlockCc { block: 0, cc: Some(102) }));
        let _ = ask(&mut app, "set", json!({ "position": 1, "on_off_cc": "none" }));
        assert!(matches!(marker_sent(&cmds).0[0], Cmd::SetBlockCc { block: 0, cc: None }));
        for bad in [json!(128), json!("lots")] {
            assert!(ask(&mut app, "set", json!({ "position": 1, "on_off_cc": bad })).try_recv().unwrap().is_err());
        }
        assert!(cmds.try_iter().next().is_none());
    }
}
