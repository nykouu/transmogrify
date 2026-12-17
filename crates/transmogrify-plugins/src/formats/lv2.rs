//! LV2 plugins, through the lilv library. lilv is opened when needed rather
//! than linked, so the app also runs where it is not installed.

use std::collections::HashMap;
use std::ffi::{c_char, c_void, CStr, CString};
use std::sync::{Mutex, OnceLock};

use anyhow::{bail, Context as _, Result};

use super::{text, Channels, Instance, ThreadOnly};
use crate::{Format, Param, PluginInfo, PluginRef, MAX_BLOCK, SAMPLE_RATE};

type World = c_void;
type Plugins = c_void;
type PluginPtr = *const c_void;
type Port = *const c_void;
type Node = c_void;
type Iter = *mut c_void;

/// Declares the lilv functions used and how to find them.
macro_rules! lilv {
    ($($name:ident: fn($($arg:ty),*) $(-> $ret:ty)?;)*) => {
        #[allow(non_snake_case)]
        struct Lilv { $($name: unsafe extern "C" fn($($arg),*) $(-> $ret)?,)* }

        impl Lilv {
            unsafe fn open() -> Result<Self> {
                let library = libloading::Library::new("liblilv-0.so.0")
                    .context("LV2 plugins need the lilv library")?;
                let library = Box::leak(Box::new(library));
                Ok(Self { $($name: *library.get(concat!("lilv_", stringify!($name), "\0").as_bytes())?,)* })
            }
        }
    };
}

lilv! {
    world_new: fn() -> *mut World;
    world_load_all: fn(*mut World);
    world_get_all_plugins: fn(*const World) -> *const Plugins;
    plugins_begin: fn(*const Plugins) -> Iter;
    plugins_next: fn(*const Plugins, Iter) -> Iter;
    plugins_is_end: fn(*const Plugins, Iter) -> bool;
    plugins_get: fn(*const Plugins, Iter) -> PluginPtr;
    plugins_get_by_uri: fn(*const Plugins, *const Node) -> PluginPtr;
    new_uri: fn(*mut World, *const c_char) -> *mut Node;
    node_as_string: fn(*const Node) -> *const c_char;
    node_as_uri: fn(*const Node) -> *const c_char;
    node_free: fn(*mut Node);
    nodes_begin: fn(*const c_void) -> Iter;
    nodes_next: fn(*const c_void, Iter) -> Iter;
    nodes_is_end: fn(*const c_void, Iter) -> bool;
    nodes_get: fn(*const c_void, Iter) -> *const Node;
    plugin_verify: fn(PluginPtr) -> bool;
    plugin_get_uri: fn(PluginPtr) -> *const Node;
    plugin_get_name: fn(PluginPtr) -> *mut Node;
    plugin_get_author_name: fn(PluginPtr) -> *mut Node;
    plugin_get_required_features: fn(PluginPtr) -> *mut c_void;
    plugin_get_num_ports: fn(PluginPtr) -> u32;
    plugin_get_port_by_index: fn(PluginPtr, u32) -> Port;
    plugin_get_port_ranges_float: fn(PluginPtr, *mut f32, *mut f32, *mut f32);
    plugin_instantiate: fn(PluginPtr, f64, *const *const Feature) -> *mut LilvInstance;
    port_is_a: fn(PluginPtr, Port, *const Node) -> bool;
    port_get_name: fn(PluginPtr, Port) -> *mut Node;
    port_has_property: fn(PluginPtr, Port, *const Node) -> bool;
}

#[repr(C)]
struct Feature {
    uri: *const c_char,
    data: *mut c_void,
}

#[repr(C)]
struct Descriptor {
    uri: *const c_char,
    instantiate: *const c_void,
    connect_port: Option<unsafe extern "C" fn(*mut c_void, u32, *mut c_void)>,
    activate: Option<unsafe extern "C" fn(*mut c_void)>,
    run: Option<unsafe extern "C" fn(*mut c_void, u32)>,
    deactivate: Option<unsafe extern "C" fn(*mut c_void)>,
    cleanup: Option<unsafe extern "C" fn(*mut c_void)>,
    extension_data: Option<unsafe extern "C" fn(*const c_char) -> *const c_void>,
}

#[repr(C)]
struct LilvInstance {
    descriptor: *const Descriptor,
    handle: *mut c_void,
    private: *mut c_void,
}

// ── Features offered to plugins ─────────────────────────────────────────────

static URIS: Mutex<Vec<CString>> = Mutex::new(Vec::new());

fn map_uri(uri: &CStr) -> u32 {
    let Ok(mut uris) = URIS.lock() else {
        return 0;
    };
    if let Some(index) = uris.iter().position(|known| known.as_c_str() == uri) {
        return index as u32 + 1;
    }
    uris.push(uri.to_owned());
    uris.len() as u32
}

unsafe extern "C" fn map(_: *mut c_void, uri: *const c_char) -> u32 {
    map_uri(CStr::from_ptr(uri))
}
unsafe extern "C" fn unmap(_: *mut c_void, id: u32) -> *const c_char {
    // The strings are never removed, so the pointer stays valid.
    URIS.lock()
        .ok()
        .and_then(|uris| {
            uris.get((id as usize).wrapping_sub(1))
                .map(|uri| uri.as_ptr())
        })
        .unwrap_or(std::ptr::null())
}

#[repr(C)]
struct Mapper {
    handle: *mut c_void,
    function: *const c_void,
}

#[repr(C)]
struct OptionItem {
    context: u32,
    subject: u32,
    key: u32,
    size: u32,
    kind: u32,
    value: *const c_void,
}

/// "Work" is what a plugin must not do in real time. Our audio thread is not
/// a realtime thread, so it is simply done on the spot.
#[repr(C)]
struct WorkInterface {
    work: Option<
        unsafe extern "C" fn(
            *mut c_void,
            unsafe extern "C" fn(*mut c_void, u32, *const c_void) -> i32,
            *mut c_void,
            u32,
            *const c_void,
        ) -> i32,
    >,
    respond: Option<unsafe extern "C" fn(*mut c_void, u32, *const c_void) -> i32>,
    end: Option<unsafe extern "C" fn(*mut c_void) -> i32>,
}

#[derive(Default)]
struct Worker {
    /// The plugin and its interface, once it exists.
    target: OnceLock<(usize, usize)>,
    responses: Mutex<Vec<Vec<u8>>>,
}

unsafe extern "C" fn respond(handle: *mut c_void, size: u32, data: *const c_void) -> i32 {
    let worker = &*handle.cast::<Worker>();
    let bytes = if data.is_null() {
        Vec::new()
    } else {
        std::slice::from_raw_parts(data.cast::<u8>(), size as usize).to_vec()
    };
    if let Ok(mut responses) = worker.responses.lock() {
        responses.push(bytes);
    }
    0
}

unsafe extern "C" fn schedule(handle: *mut c_void, size: u32, data: *const c_void) -> i32 {
    let worker = &*handle.cast::<Worker>();
    let Some(&(plugin, interface)) = worker.target.get() else {
        return 1;
    };
    match (*(interface as *const WorkInterface)).work {
        Some(work) => work(plugin as *mut c_void, respond, handle, size, data),
        None => 1,
    }
}

const SUPPORTED: [&str; 10] = [
    "http://lv2plug.in/ns/ext/urid#map",
    "http://lv2plug.in/ns/ext/urid#unmap",
    "http://lv2plug.in/ns/ext/options#options",
    "http://lv2plug.in/ns/ext/buf-size#boundedBlockLength",
    "http://lv2plug.in/ns/ext/worker#schedule",
    "http://lv2plug.in/ns/lv2core#isLive",
    "http://lv2plug.in/ns/lv2core#hardRTCapable",
    "http://lv2plug.in/ns/lv2core#inPlaceBroken",
    "http://lv2plug.in/ns/ext/state#loadDefaultState",
    "http://lv2plug.in/ns/ext/state#threadSafeRestore",
];

// ── Finding plugins ─────────────────────────────────────────────────────────

struct Library {
    lilv: Lilv,
    world: *mut World,
    plugins: *const Plugins,
}

impl Library {
    unsafe fn open() -> Result<Self> {
        let lilv = Lilv::open()?;
        let world = (lilv.world_new)();
        (lilv.world_load_all)(world);
        let plugins = (lilv.world_get_all_plugins)(world);
        Ok(Self {
            lilv,
            world,
            plugins,
        })
    }

    unsafe fn uri(&self, uri: &str) -> *mut Node {
        CString::new(uri).map_or(std::ptr::null_mut(), |uri| {
            (self.lilv.new_uri)(self.world, uri.as_ptr())
        })
    }

    /// Text of a node that has to be freed.
    unsafe fn take_text(&self, node: *mut Node) -> String {
        if node.is_null() {
            return String::new();
        }
        let string = text((self.lilv.node_as_string)(node));
        (self.lilv.node_free)(node);
        string
    }

    /// Port numbers of `plugin` that are of both classes.
    unsafe fn ports(&self, plugin: PluginPtr, classes: [&str; 2]) -> Vec<u32> {
        let classes = classes.map(|class| self.uri(&format!("http://lv2plug.in/ns/{class}")));
        let ports = (0..(self.lilv.plugin_get_num_ports)(plugin))
            .filter(|&index| {
                let port = (self.lilv.plugin_get_port_by_index)(plugin, index);
                classes
                    .iter()
                    .all(|class| (self.lilv.port_is_a)(plugin, port, *class))
            })
            .collect();
        for class in classes {
            (self.lilv.node_free)(class);
        }
        ports
    }

    /// Everything the plugin insists on is something we offer.
    unsafe fn runs_here(&self, plugin: PluginPtr) -> bool {
        let required = (self.lilv.plugin_get_required_features)(plugin);
        if required.is_null() {
            return true;
        }
        let mut at = (self.lilv.nodes_begin)(required);
        while !(self.lilv.nodes_is_end)(required, at) {
            let uri = text((self.lilv.node_as_uri)((self.lilv.nodes_get)(required, at)));
            if !SUPPORTED.contains(&uri.as_str()) {
                return false;
            }
            at = (self.lilv.nodes_next)(required, at);
        }
        true
    }
}

const AUDIO: &str = "lv2core#AudioPort";
const CONTROL: &str = "lv2core#ControlPort";
const INPUT: &str = "lv2core#InputPort";
const OUTPUT: &str = "lv2core#OutputPort";

pub fn describe() -> Result<Vec<PluginRef>> {
    // SAFETY: lilv's functions are used as its documentation says. This only
    // reads descriptions; no plugin code runs.
    unsafe {
        let library = Library::open()?;
        let lilv = &library.lilv;
        let mut found = Vec::new();
        let mut at = (lilv.plugins_begin)(library.plugins);
        while !(lilv.plugins_is_end)(library.plugins, at) {
            let plugin = (lilv.plugins_get)(library.plugins, at);
            at = (lilv.plugins_next)(library.plugins, at);
            if !(lilv.plugin_verify)(plugin)
                || !library.runs_here(plugin)
                || library.ports(plugin, [AUDIO, INPUT]).is_empty()
                || library.ports(plugin, [AUDIO, OUTPUT]).is_empty()
            {
                continue;
            }
            found.push(PluginRef {
                format: Format::Lv2,
                path: String::new(),
                uid: text((lilv.node_as_uri)((lilv.plugin_get_uri)(plugin))),
                name: library.take_text((lilv.plugin_get_name)(plugin)),
                vendor: library.take_text((lilv.plugin_get_author_name)(plugin)),
            });
        }
        Ok(found)
    }
}

// ── Running a plugin ────────────────────────────────────────────────────────

/// An event sequence with nothing in it, with room for what plugins send.
#[repr(C, align(8))]
struct Sequence {
    size: u32,
    kind: u32,
    unit: u32,
    pad: u32,
    room: [u8; 65_536],
}

struct Audio {
    inputs: Channels,
    outputs: Channels,
    /// Event ports: is it an input?
    events: Vec<(bool, Box<Sequence>)>,
}

pub struct Lv2 {
    instance: *mut LilvInstance,
    name: String,
    params: Vec<Param>,
    /// One value per port, at an address the plugin reads directly.
    controls: ThreadOnly<Vec<f32>>,
    /// The same values for the main thread.
    values: Mutex<HashMap<u32, f64>>,
    audio: ThreadOnly<Audio>,
    worker: Box<Worker>,
    sequence: u32,
    chunk: u32,
}

// SAFETY: see `Instance` for which thread calls what.
unsafe impl Send for Lv2 {}
unsafe impl Sync for Lv2 {}

impl Lv2 {
    pub fn load(wanted: &PluginRef) -> Result<Self> {
        // SAFETY: lilv and the plugin are used as LV2 prescribes; everything
        // passed to the plugin is kept for the life of the process.
        unsafe {
            let library = Library::open()?;
            let lilv = &library.lilv;
            let uri = library.uri(&wanted.uid);
            let plugin = (lilv.plugins_get_by_uri)(library.plugins, uri);
            if plugin.is_null() {
                bail!("the plugin is not installed any more");
            }
            if !library.runs_here(plugin) {
                bail!("the plugin needs something this app does not offer");
            }

            let keep =
                |value: i32| -> *const c_void { (&raw const *Box::leak(Box::new(value))).cast() };
            let int = map_uri(c"http://lv2plug.in/ns/ext/atom#Int");
            let float = map_uri(c"http://lv2plug.in/ns/ext/atom#Float");
            let option = |key: &CStr, kind: u32, value| OptionItem {
                context: 0,
                subject: 0,
                key: map_uri(key),
                size: 4,
                kind,
                value,
            };
            let rate: &'static f32 = Box::leak(Box::new(SAMPLE_RATE as f32));
            let block = MAX_BLOCK as i32;
            let options = Box::leak(Box::new([
                option(
                    c"http://lv2plug.in/ns/ext/buf-size#minBlockLength",
                    int,
                    keep(1),
                ),
                option(
                    c"http://lv2plug.in/ns/ext/buf-size#maxBlockLength",
                    int,
                    keep(block),
                ),
                option(
                    c"http://lv2plug.in/ns/ext/buf-size#nominalBlockLength",
                    int,
                    keep(block),
                ),
                option(
                    c"http://lv2plug.in/ns/ext/buf-size#sequenceSize",
                    int,
                    keep(65_536),
                ),
                option(
                    c"http://lv2plug.in/ns/ext/parameters#sampleRate",
                    float,
                    (&raw const *rate).cast(),
                ),
                OptionItem {
                    context: 0,
                    subject: 0,
                    key: 0,
                    size: 0,
                    kind: 0,
                    value: std::ptr::null(),
                },
            ]));
            let mapper = |function: *const c_void| -> *mut c_void {
                (&raw mut *Box::leak(Box::new(Mapper {
                    handle: std::ptr::null_mut(),
                    function,
                })))
                    .cast()
            };
            let worker = Box::new(Worker::default());
            let scheduler: *mut c_void = (&raw mut *Box::leak(Box::new(Mapper {
                handle: (&raw const *worker).cast_mut().cast(),
                function: schedule as *const c_void,
            })))
                .cast();
            let feature = |uri: &'static CStr, data: *mut c_void| -> *const Feature {
                Box::leak(Box::new(Feature {
                    uri: uri.as_ptr(),
                    data,
                }))
            };
            let features = [
                feature(
                    c"http://lv2plug.in/ns/ext/urid#map",
                    mapper(map as *const c_void),
                ),
                feature(
                    c"http://lv2plug.in/ns/ext/urid#unmap",
                    mapper(unmap as *const c_void),
                ),
                feature(
                    c"http://lv2plug.in/ns/ext/options#options",
                    options.as_mut_ptr().cast(),
                ),
                feature(
                    c"http://lv2plug.in/ns/ext/buf-size#boundedBlockLength",
                    std::ptr::null_mut(),
                ),
                feature(c"http://lv2plug.in/ns/ext/worker#schedule", scheduler),
                std::ptr::null(),
            ];
            let features = Box::leak(Box::new(features));
            let instance = (lilv.plugin_instantiate)(plugin, SAMPLE_RATE.into(), features.as_ptr());
            if instance.is_null() {
                bail!("the plugin could not start");
            }
            let (descriptor, handle) = (&*(*instance).descriptor, (*instance).handle);
            if let Some(get) = descriptor.extension_data {
                let interface = get(c"http://lv2plug.in/ns/ext/worker#interface".as_ptr());
                if !interface.is_null() {
                    let _ = worker.target.set((handle as usize, interface as usize));
                }
            }

            // Connect every port to something.
            let count = (lilv.plugin_get_num_ports)(plugin) as usize;
            let (mut min, mut max, mut default) =
                (vec![0f32; count], vec![0f32; count], vec![0f32; count]);
            (lilv.plugin_get_port_ranges_float)(
                plugin,
                min.as_mut_ptr(),
                max.as_mut_ptr(),
                default.as_mut_ptr(),
            );
            let or = |value: f32, other: f32| if value.is_finite() { value } else { other };
            let mut controls: Vec<f32> = default
                .iter()
                .zip(&min)
                .map(|(default, min)| or(*default, or(*min, 0.0)))
                .collect();
            let connect = descriptor.connect_port.context("broken plugin")?;
            for (index, value) in controls.iter_mut().enumerate() {
                connect(handle, index as u32, (&raw mut *value).cast());
            }
            let sequence = map_uri(c"http://lv2plug.in/ns/ext/atom#Sequence");
            let chunk = map_uri(c"http://lv2plug.in/ns/ext/atom#Chunk");
            let mut audio = Audio {
                inputs: Channels::new(library.ports(plugin, [AUDIO, INPUT]).len()),
                outputs: Channels::new(library.ports(plugin, [AUDIO, OUTPUT]).len()),
                events: Vec::new(),
            };
            for (direction, channels) in [(INPUT, &audio.inputs), (OUTPUT, &audio.outputs)] {
                let ports = library.ports(plugin, [AUDIO, direction]);
                for (port, buffer) in ports.into_iter().zip(&channels.pointers) {
                    connect(handle, port, buffer.cast());
                }
                for port in library.ports(plugin, ["lv2core#CVPort", direction]) {
                    let buffer = Box::leak(Box::new([0f32; MAX_BLOCK]));
                    connect(handle, port, buffer.as_mut_ptr().cast());
                }
            }
            for direction in [INPUT, OUTPUT] {
                for port in library.ports(plugin, ["ext/atom#AtomPort", direction]) {
                    let mut events = Box::new(Sequence {
                        size: 8,
                        kind: sequence,
                        unit: 0,
                        pad: 0,
                        room: [0; 65_536],
                    });
                    connect(handle, port, (&raw mut *events).cast());
                    audio.events.push((direction == INPUT, events));
                }
            }

            let property = |name: &str| library.uri(&format!("http://lv2plug.in/ns/{name}"));
            let toggled = property("lv2core#toggled");
            let integer = property("lv2core#integer");
            let enumeration = property("lv2core#enumeration");
            let hidden = property("ext/port-props#notOnGUI");
            let rate_scaled = property("lv2core#sampleRate");
            let mut params = Vec::new();
            for index in library.ports(plugin, [CONTROL, INPUT]) {
                let port = (lilv.plugin_get_port_by_index)(plugin, index);
                let has = |property| (lilv.port_has_property)(plugin, port, property);
                if has(hidden) {
                    continue;
                }
                let i = index as usize;
                let scale = if has(rate_scaled) {
                    SAMPLE_RATE as f32
                } else {
                    1.0
                };
                let low = or(min[i], 0.0) * scale;
                let high = (or(max[i], 1.0) * scale).max(low);
                let steps = if has(toggled) {
                    1
                } else if has(integer) || has(enumeration) {
                    (high - low).round().max(1.0) as u32
                } else {
                    0
                };
                params.push(Param {
                    id: index,
                    name: library.take_text((lilv.port_get_name)(plugin, port)),
                    min: low.into(),
                    max: high.into(),
                    default: controls[i].into(),
                    value: controls[i].into(),
                    steps,
                    text: String::new(),
                });
            }

            if let Some(activate) = descriptor.activate {
                activate(handle);
            }
            let name = library.take_text((lilv.plugin_get_name)(plugin));
            Ok(Self {
                instance,
                name,
                values: Mutex::new(params.iter().map(|p| (p.id, p.value)).collect()),
                params,
                controls: ThreadOnly::new(controls),
                audio: ThreadOnly::new(audio),
                worker,
                sequence,
                chunk,
            })
        }
    }
}

impl Instance for Lv2 {
    fn info(&self) -> PluginInfo {
        let mut params = self.params.clone();
        if let Ok(values) = self.values.lock() {
            for param in &mut params {
                param.value = values.get(&param.id).copied().unwrap_or(param.value);
                param.text = self.text(param.id, param.value);
            }
        }
        PluginInfo {
            name: self.name.clone(),
            has_editor: false,
            params,
        }
    }

    fn process(&self, samples: &mut [f32], changes: &[(u32, f64)]) {
        // SAFETY: audio thread. The vector is not resized, so the addresses
        // the plugin knows stay valid.
        unsafe {
            let controls = self.controls.get();
            for &(id, value) in changes {
                if let Some(control) = controls.get_mut(id as usize) {
                    *control = value as f32;
                }
            }
            let audio = self.audio.get();
            for (input, events) in &mut audio.events {
                events.size = if *input { 8 } else { 65_536 };
                events.kind = if *input { self.sequence } else { self.chunk };
            }
            audio.inputs.fill(samples);
            let descriptor = &*(*self.instance).descriptor;
            let handle = (*self.instance).handle;
            let Some(run) = descriptor.run else {
                return;
            };
            run(handle, samples.len() as u32);
            if let Some(&(_, interface)) = self.worker.target.get() {
                let interface = &*(interface as *const WorkInterface);
                let responses = self
                    .worker
                    .responses
                    .lock()
                    .map(|mut responses| std::mem::take(&mut *responses))
                    .unwrap_or_default();
                if let Some(respond) = interface.respond {
                    for response in responses {
                        respond(handle, response.len() as u32, response.as_ptr().cast());
                    }
                }
                if let Some(end) = interface.end {
                    end(handle);
                }
            }
            audio.outputs.mix_into(samples);
        }
    }

    fn set_param(&self, id: u32, value: f64) {
        if let Ok(mut values) = self.values.lock() {
            values.insert(id, value);
        }
    }

    fn text(&self, id: u32, value: f64) -> String {
        let steps = self
            .params
            .iter()
            .find(|p| p.id == id)
            .map_or(0, |p| p.steps);
        if steps > 0 {
            format!("{value:.0}")
        } else if value.abs() >= 100.0 {
            format!("{value:.1}")
        } else {
            format!("{value:.2}")
        }
    }

    fn save(&self) -> Option<Vec<u8>> {
        serde_json::to_vec(&*self.values.lock().ok()?).ok()
    }

    fn load(&self, state: &[u8]) {
        let Ok(saved) = serde_json::from_slice::<HashMap<u32, f64>>(state) else {
            return;
        };
        // SAFETY: states are loaded before any audio is processed.
        let controls = unsafe { self.controls.get() };
        if let Ok(mut values) = self.values.lock() {
            for param in &self.params {
                if let Some(value) = saved.get(&param.id) {
                    values.insert(param.id, *value);
                    controls[param.id as usize] = *value as f32;
                }
            }
        }
    }
}
