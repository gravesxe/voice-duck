//! voice-duck: lowers other apps' audio while someone is speaking in a voice app (the --source streams).
//!
//! Detection: a passive capture stream is linked to each of the voice app's playback streams and measures the
//! RMS of every buffer. Ducking: the `volume` prop of every other playback stream is ramped down. That prop is a
//! multiplier separate from `channelVolumes` (the per-app volume pavucontrol/wpctl show and WirePlumber
//! persists), so user volumes are never touched and nothing is saved to disk.
//!
//! Event-driven and single-threaded: the gain ramp runs in the capture callbacks (only while the voice app's
//! stream is running), plus one 1 Hz safety tick that restores volume if the voice app's stream stops mid-duck.

use pipewire as pw;
use pw::{
    node::Node,
    properties::properties,
    spa::{
        self,
        param::{
            ParamType,
            audio::{AudioFormat, AudioInfoRaw},
        },
        pod::{Object, Pod, Property, Value, serialize::PodSerializer},
        utils::{Direction, SpaTypes},
    },
    stream::{StreamFlags, StreamListener, StreamRc},
    types::ObjectType,
};
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    io::Cursor,
    rc::Rc,
    time::{Duration, Instant},
};

struct Config {
    sources: Vec<String>,
    excludes: Vec<String>,
    duck_db: f32,
    threshold: f32, // linear RMS
    attack_s: f32,
    hold_s: f32,
    release_s: f32,
}

impl Config {
    fn parse() -> Self {
        let mut c = Config {
            sources: vec![],
            excludes: vec![],
            duck_db: -12.0,
            threshold: db_to_lin(-50.0),
            attack_s: 0.08,
            hold_s: 0.7,
            release_s: 0.9,
        };
        let mut args = std::env::args().skip(1);
        while let Some(a) = args.next() {
            let mut val = || {
                args.next()
                    .unwrap_or_else(|| usage(&format!("{a} needs a value")))
            };
            let num = |s: String| {
                s.parse::<f32>()
                    .ok()
                    .filter(|v| v.is_finite())
                    .unwrap_or_else(|| usage(&format!("bad number: {s}")))
            };
            match a.as_str() {
                "--source" => c.sources.push(val()),
                "--exclude" => c.excludes.push(val()),
                "--duck-volume" => c.duck_db = percent_to_db(num(val())),
                "--threshold-db" => c.threshold = db_to_lin(-num(val()).abs()),
                "--attack-ms" => c.attack_s = num(val()).max(1.0) / 1000.0,
                "--hold-ms" => c.hold_s = num(val()).max(0.0) / 1000.0,
                "--release-ms" => c.release_s = num(val()).max(1.0) / 1000.0,
                "-h" | "--help" => usage(""),
                _ => usage(&format!("unknown argument: {a}")),
            }
        }
        if c.sources.is_empty() {
            usage("at least one --source is required");
        }
        c
    }

    /// Matched case-insensitively against application.name and node.name (the registry's global props carry no
    /// process binary). A trailing `*` matches a prefix (e.g. `cpal-pulseaudio-*`, whose name carries the PID).
    fn matches(list: &[String], props: &spa::utils::dict::DictRef) -> bool {
        ["application.name", "node.name"]
            .iter()
            .filter_map(|k| props.get(k))
            .any(|v| {
                list.iter().any(|n| match n.strip_suffix('*') {
                    // get() rather than slicing: a non-ASCII name could put the cut mid-character
                    Some(prefix) => v
                        .get(..prefix.len())
                        .is_some_and(|h| h.eq_ignore_ascii_case(prefix)),
                    None => n.eq_ignore_ascii_case(v),
                })
            })
    }
}

fn usage(err: &str) -> ! {
    if !err.is_empty() {
        eprintln!("voice-duck: {err}");
    }
    eprintln!(
        "usage: voice-duck --source APP... [--exclude APP]... [--duck-volume 25] [--threshold-db 50]\n\
         \x20                 [--attack-ms 80] [--hold-ms 700] [--release-ms 900]\n\
         APP matches application.name or node.name; a trailing * matches a prefix\n\
         --duck-volume: % of its own volume every other playback stream (not a source, not excluded) plays at"
    );
    std::process::exit(if err.is_empty() { 0 } else { 2 })
}

fn db_to_lin(db: f32) -> f32 {
    10f32.powf(db / 20.0)
}

/// "Play at 25%" -> volume x0.25 -> -12 dB. The ramp runs in dB (even-sounding fades), so 0% is capped at
/// -96 dB, inaudible but finite.
fn percent_to_db(percent: f32) -> f32 {
    (20.0 * (percent.clamp(0.0, 100.0) / 100.0).log10()).max(-96.0)
}

fn volume_pod(volume: f32) -> Vec<u8> {
    let obj = Object {
        type_: SpaTypes::ObjectParamProps.as_raw(),
        id: ParamType::Props.as_raw(),
        properties: vec![Property::new(
            spa::sys::SPA_PROP_volume,
            Value::Float(volume),
        )],
    };
    PodSerializer::serialize(Cursor::new(Vec::new()), &Value::Object(obj))
        .unwrap()
        .0
        .into_inner()
}

/// Gain state and the streams being ducked
struct Ducker {
    cfg: Config,
    targets: HashMap<u32, Node>,
    gain_db: f32,   // current ramp position (0 = no duck)
    applied: f32,   // linear volume last sent to the targets
    hold_left: f32, // seconds until release may start
    last_tick: Option<Instant>,
}

impl Ducker {
    fn send(node: &Node, volume: f32) {
        let pod = volume_pod(volume);
        node.set_param(ParamType::Props, 0, Pod::from_bytes(&pod).unwrap());
    }

    fn apply(&mut self) {
        let lin = db_to_lin(self.gain_db);
        if (lin - self.applied).abs() < 1e-4 {
            return;
        }
        let pod = volume_pod(lin);
        let pod = Pod::from_bytes(&pod).unwrap();
        for node in self.targets.values() {
            node.set_param(ParamType::Props, 0, pod);
        }
        if (self.applied == 1.0) != (lin == 1.0) {
            eprintln!(
                "voice-duck: {}",
                if lin < 1.0 { "ducking" } else { "restored" }
            );
        }
        self.applied = lin;
    }

    /// Called once per captured buffer from any voice stream
    fn feed(&mut self, voice: bool) {
        let now = Instant::now();
        // Two voice streams both feeding must not double the ramp speed: step by wall time, not buffer length
        // First buffer after (re)start has no previous tick: use a nominal 20 ms step
        let dt = self
            .last_tick
            .map_or(0.02, |t| (now - t).as_secs_f32().min(0.1));
        self.last_tick = Some(now);

        if voice {
            self.hold_left = self.cfg.hold_s;
        } else {
            self.hold_left = (self.hold_left - dt).max(0.0);
        }
        let duck = self.cfg.duck_db;
        let target = if self.hold_left > 0.0 { duck } else { 0.0 };
        let range = -duck;
        self.gain_db = if self.gain_db > target {
            (self.gain_db - range / self.cfg.attack_s * dt).max(target)
        } else {
            (self.gain_db + range / self.cfg.release_s * dt).min(target)
        };
        self.apply();
    }

    fn reset(&mut self) {
        self.gain_db = 0.0;
        self.hold_left = 0.0;
        self.last_tick = None;
        self.apply();
    }
}

type SignalHandler = Box<dyn Fn()>;

struct Source {
    _stream: StreamRc,
    _listener: StreamListener<()>,
}

fn main() -> Result<(), pw::Error> {
    let cfg = Config::parse();
    pw::init();

    let mainloop = pw::main_loop::MainLoopRc::new(None)?;

    // Signal sources block SIGTERM/SIGINT in the calling thread, so they must exist before the context spawns
    // PipeWire's data thread: otherwise that thread inherits an unblocked mask and the default action kills us
    // mid-duck. The real handler is filled in once the core exists.
    let on_signal: Rc<RefCell<Option<SignalHandler>>> = Rc::default();
    let signal_cb = || {
        let on_signal = on_signal.clone();
        move || {
            if let Some(f) = on_signal.borrow().as_ref() {
                f();
            }
        }
    };
    let _sigterm = mainloop
        .loop_()
        .add_signal_local(pw::loop_::Signal::TERM, signal_cb());
    let _sigint = mainloop
        .loop_()
        .add_signal_local(pw::loop_::Signal::INT, signal_cb());

    let context = pw::context::ContextRc::new(&mainloop, None)?;
    let core = context.connect_rc(None)?;
    let registry = core.get_registry_rc()?;

    let ducker = Rc::new(RefCell::new(Ducker {
        cfg,
        targets: HashMap::new(),
        gain_db: 0.0,
        applied: 1.0,
        hold_left: 0.0,
        last_tick: None,
    }));
    let sources: Rc<RefCell<HashMap<u32, Source>>> = Rc::default();
    let last_buffer = Rc::new(Cell::new(Instant::now()));

    let _registry_listener = registry
        .add_listener_local()
        .global({
            let (registry, ducker, sources, core, last_buffer) = (
                registry.downgrade(),
                ducker.clone(),
                sources.clone(),
                core.clone(),
                last_buffer.clone(),
            );
            move |obj| {
                if obj.type_ != ObjectType::Node {
                    return;
                }
                let Some(props) = obj.props else { return };
                if props.get("media.class") != Some("Stream/Output/Audio") {
                    return;
                }
                let Some(registry) = registry.upgrade() else {
                    return;
                };
                let (is_source, is_excluded) = {
                    let cfg = &ducker.borrow().cfg;
                    (
                        Config::matches(&cfg.sources, props),
                        Config::matches(&cfg.excludes, props),
                    )
                };

                if is_source {
                    let Some(serial) = props.get("object.serial") else {
                        return;
                    };
                    match capture(&core, serial, obj.id, &ducker, &last_buffer) {
                        Ok(src) => {
                            sources.borrow_mut().insert(obj.id, src);
                        }
                        Err(e) => eprintln!("voice-duck: capture of node {} failed: {e}", obj.id),
                    }
                } else if !is_excluded {
                    let Ok(node) = registry.bind::<Node, _>(obj) else {
                        return;
                    };
                    let mut d = ducker.borrow_mut();
                    // Always set: brings the stream in line with the current duck, and clears a stale volume
                    // left by a previous instance that was killed mid-duck
                    Ducker::send(&node, d.applied);
                    d.targets.insert(obj.id, node);
                }
            }
        })
        .global_remove({
            let (ducker, sources) = (ducker.clone(), sources.clone());
            move |id| {
                let mut d = ducker.borrow_mut();
                d.targets.remove(&id);
                let mut s = sources.borrow_mut();
                if s.remove(&id).is_some() && s.is_empty() {
                    d.reset();
                }
            }
        })
        .register();

    // Safety tick: if the voice streams stop delivering buffers (paused, call left) while ducked, restore
    let safety = mainloop.loop_().add_timer({
        let (ducker, last_buffer) = (ducker.clone(), last_buffer.clone());
        move |_| {
            if last_buffer.get().elapsed() > Duration::from_millis(500) {
                let mut d = ducker.borrow_mut();
                if d.applied != 1.0 {
                    d.reset();
                }
            }
        }
    });
    safety.update_timer(Some(Duration::from_secs(1)), Some(Duration::from_secs(1)));

    // On SIGTERM/SIGINT, restore everything and make sure it reaches the server before exiting.
    // A broken connection (PipeWire restarted, socket gone) would leave the loop running but deaf: exit with an
    // error instead so systemd restarts us; the new instance resets every stream's volume when it binds it.
    let pending = Rc::new(Cell::new(None));
    let disconnected = Rc::new(Cell::new(false));
    let _core_listener = core
        .add_listener_local()
        .done({
            let (mainloop, pending) = (mainloop.clone(), pending.clone());
            move |id, seq| {
                if id == pw::core::PW_ID_CORE && pending.get() == Some(seq) {
                    mainloop.quit();
                }
            }
        })
        .error({
            let (mainloop, disconnected) = (mainloop.clone(), disconnected.clone());
            move |id, _seq, res, message| {
                if id == pw::core::PW_ID_CORE {
                    eprintln!("voice-duck: lost the PipeWire connection ({res}: {message})");
                    disconnected.set(true);
                    mainloop.quit();
                }
            }
        })
        .register();
    *on_signal.borrow_mut() = Some(Box::new({
        let (ducker, core, mainloop, pending) = (
            ducker.clone(),
            core.clone(),
            mainloop.clone(),
            pending.clone(),
        );
        move || {
            ducker.borrow_mut().reset();
            match core.sync(0) {
                Ok(seq) => pending.set(Some(seq)),
                Err(_) => mainloop.quit(),
            }
        }
    }));

    mainloop.run();
    if disconnected.get() {
        std::process::exit(1);
    }
    Ok(())
}

/// Passive capture stream on one voice-app playback stream; every buffer feeds the ducker
fn capture(
    core: &pw::core::CoreRc,
    serial: &str,
    id: u32,
    ducker: &Rc<RefCell<Ducker>>,
    last_buffer: &Rc<Cell<Instant>>,
) -> Result<Source, pw::Error> {
    let props = properties! {
        *pw::keys::MEDIA_TYPE => "Audio",
        *pw::keys::MEDIA_CATEGORY => "Capture",
        *pw::keys::NODE_NAME => "voice-duck",
        *pw::keys::APP_NAME => "voice-duck",
        "target.object" => serial,
        // Never keep the graph awake, never get moved to the mic if the voice stream goes away
        *pw::keys::NODE_PASSIVE => "true",
        *pw::keys::NODE_DONT_RECONNECT => "true",
        // Mono is enough to detect speech; the adapter downmixes
        "audio.channels" => "1",
        "audio.position" => "MONO",
    };
    let stream = StreamRc::new(core.clone(), &format!("voice-duck-{id}"), props)?;

    let threshold_sq = {
        let t = ducker.borrow().cfg.threshold;
        t * t
    };
    let listener = stream
        .add_local_listener::<()>()
        .process({
            let (ducker, last_buffer) = (ducker.clone(), last_buffer.clone());
            move |stream, _| {
                let Some(mut buffer) = stream.dequeue_buffer() else {
                    return;
                };
                let Some(data) = buffer.datas_mut().first_mut() else {
                    return;
                };
                let (offset, size) = (data.chunk().offset() as usize, data.chunk().size() as usize);
                let Some(bytes) = data.data() else { return };
                let Some(bytes) = bytes.get(offset..offset.saturating_add(size).min(bytes.len()))
                else {
                    return;
                };
                let n = bytes.len() / 4;
                if n == 0 {
                    return;
                }
                let sum_sq: f32 = bytes
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|&b| {
                        let s = f32::from_le_bytes(b);
                        s * s
                    })
                    .sum();
                last_buffer.set(Instant::now());
                ducker.borrow_mut().feed(sum_sq / n as f32 > threshold_sq);
            }
        })
        .register()?;

    let mut info = AudioInfoRaw::new();
    info.set_format(AudioFormat::F32LE);
    info.set_channels(1);
    let format = PodSerializer::serialize(
        Cursor::new(Vec::new()),
        &Value::Object(Object {
            type_: SpaTypes::ObjectParamFormat.as_raw(),
            id: ParamType::EnumFormat.as_raw(),
            properties: info.into(),
        }),
    )
    .unwrap()
    .0
    .into_inner();
    let mut params = [Pod::from_bytes(&format).unwrap()];

    stream.connect(
        Direction::Input,
        None,
        StreamFlags::AUTOCONNECT | StreamFlags::MAP_BUFFERS,
        &mut params,
    )?;
    Ok(Source {
        _stream: stream,
        _listener: listener,
    })
}
