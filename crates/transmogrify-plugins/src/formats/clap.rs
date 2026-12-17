//! CLAP plugins.

use std::ffi::{c_char, c_void, CStr, CString};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::thread::ThreadId;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context as _, Result};
use clap_sys::audio_buffer::clap_audio_buffer;
use clap_sys::entry::clap_plugin_entry;
use clap_sys::events::{
    clap_event_header, clap_event_param_value, clap_input_events, clap_output_events,
    CLAP_CORE_EVENT_SPACE_ID, CLAP_EVENT_PARAM_VALUE,
};
use clap_sys::ext::audio_ports::{
    clap_audio_port_info, clap_plugin_audio_ports, CLAP_EXT_AUDIO_PORTS,
};
use clap_sys::ext::gui::{
    clap_host_gui, clap_plugin_gui, clap_window, clap_window_handle, CLAP_EXT_GUI,
    CLAP_WINDOW_API_X11,
};
use clap_sys::ext::latency::{clap_host_latency, CLAP_EXT_LATENCY};
use clap_sys::ext::params::{
    clap_host_params, clap_param_info, clap_plugin_params, CLAP_EXT_PARAMS, CLAP_PARAM_IS_BYPASS,
    CLAP_PARAM_IS_HIDDEN, CLAP_PARAM_IS_READONLY, CLAP_PARAM_IS_STEPPED,
};
use clap_sys::ext::posix_fd_support::{
    clap_host_posix_fd_support, clap_plugin_posix_fd_support, CLAP_EXT_POSIX_FD_SUPPORT,
    CLAP_POSIX_FD_ERROR, CLAP_POSIX_FD_READ, CLAP_POSIX_FD_WRITE,
};
use clap_sys::ext::state::{clap_host_state, clap_plugin_state, CLAP_EXT_STATE};
use clap_sys::ext::thread_check::{clap_host_thread_check, CLAP_EXT_THREAD_CHECK};
use clap_sys::ext::timer_support::{
    clap_host_timer_support, clap_plugin_timer_support, CLAP_EXT_TIMER_SUPPORT,
};
use clap_sys::factory::plugin_factory::{clap_plugin_factory, CLAP_PLUGIN_FACTORY_ID};
use clap_sys::host::clap_host;
use clap_sys::plugin::{clap_plugin, clap_plugin_descriptor};
use clap_sys::process::{clap_process, CLAP_PROCESS_ERROR};
use clap_sys::stream::{clap_istream, clap_ostream};
use clap_sys::version::CLAP_VERSION;

use super::{buffer_text, poll, text, Channels, Idle, Instance, ThreadOnly};
use crate::{Format, Param, PluginInfo, PluginRef, MAX_BLOCK, SAMPLE_RATE};

struct Library {
    /// Plugins do not survive being unloaded, so this stays open.
    factory: *const clap_plugin_factory,
}

impl Library {
    fn open(path: &str) -> Result<Self> {
        // SAFETY: loading a plugin runs its code; that is the point, and why
        // it happens in a separate process.
        unsafe {
            let library = libloading::Library::new(path).context("could not open the plugin")?;
            let library = Box::leak(Box::new(library));
            let entry: libloading::Symbol<*const clap_plugin_entry> =
                library.get(b"clap_entry\0").context("not a CLAP plugin")?;
            let entry = &**entry;
            let c_path = CString::new(path)?;
            let init = entry.init.context("broken CLAP plugin")?;
            if !init(c_path.as_ptr()) {
                bail!("the plugin could not start");
            }
            let get = entry.get_factory.context("broken CLAP plugin")?;
            let factory = get(CLAP_PLUGIN_FACTORY_ID.as_ptr()).cast::<clap_plugin_factory>();
            if factory.is_null() {
                bail!("the file holds no plugins");
            }
            Ok(Self { factory })
        }
    }

    fn descriptors(&self) -> Vec<&'static clap_plugin_descriptor> {
        // SAFETY: the factory and its descriptors live as long as the library.
        unsafe {
            let factory = &*self.factory;
            let (Some(count), Some(get)) =
                (factory.get_plugin_count, factory.get_plugin_descriptor)
            else {
                return Vec::new();
            };
            (0..count(self.factory))
                .filter_map(|index| get(self.factory, index).as_ref())
                .collect()
        }
    }
}

fn is_effect(descriptor: &clap_plugin_descriptor) -> bool {
    let mut features = descriptor.features;
    let mut instrument = false;
    // SAFETY: a null-terminated list of strings.
    unsafe {
        while !features.is_null() && !(*features).is_null() {
            let feature = CStr::from_ptr(*features).to_bytes();
            if feature == b"audio-effect" {
                return true;
            }
            instrument |= matches!(feature, b"instrument" | b"note-effect" | b"note-detector");
            features = features.add(1);
        }
    }
    !instrument
}

pub fn describe(path: &str) -> Result<Vec<PluginRef>> {
    Ok(Library::open(path)?
        .descriptors()
        .into_iter()
        .filter(|descriptor| is_effect(descriptor))
        // SAFETY: descriptor strings are valid or null.
        .map(|descriptor| unsafe {
            PluginRef {
                format: Format::Clap,
                path: path.to_string(),
                uid: text(descriptor.id),
                name: text(descriptor.name),
                vendor: text(descriptor.vendor),
            }
        })
        .collect())
}

struct Timer {
    id: u32,
    period: Duration,
    last: Instant,
}

/// What the plugin can reach through its `clap_host` pointer.
struct HostData {
    main: ThreadId,
    callback: AtomicBool,
    idle: Mutex<Idle>,
    timers: Mutex<Vec<Timer>>,
    descriptors: Mutex<Vec<(i32, u32)>>,
}

unsafe fn data<'a>(host: *const clap_host) -> &'a HostData {
    &*(*host).host_data.cast::<HostData>()
}

fn with_idle(host: *const clap_host, change: impl FnOnce(&mut Idle)) {
    // SAFETY: the plugin passes the host it was given.
    if let Ok(mut idle) = unsafe { data(host) }.idle.lock() {
        change(&mut idle);
    }
}

unsafe extern "C" fn get_extension(_: *const clap_host, id: *const c_char) -> *const c_void {
    static PARAMS: clap_host_params = clap_host_params {
        rescan: Some(rescan),
        clear: Some(clear),
        // Audio always flows, so changes are picked up anyway.
        request_flush: Some(ignore),
    };
    static STATE: clap_host_state = clap_host_state {
        mark_dirty: Some(mark_dirty),
    };
    static GUI: clap_host_gui = clap_host_gui {
        resize_hints_changed: Some(ignore),
        request_resize: Some(request_resize),
        request_show: Some(request_show),
        request_hide: Some(request_show),
        closed: Some(closed),
    };
    static LATENCY: clap_host_latency = clap_host_latency {
        changed: Some(ignore),
    };
    static THREADS: clap_host_thread_check = clap_host_thread_check {
        is_main_thread: Some(is_main),
        is_audio_thread: Some(is_audio),
    };
    static TIMERS: clap_host_timer_support = clap_host_timer_support {
        register_timer: Some(register_timer),
        unregister_timer: Some(unregister_timer),
    };
    static DESCRIPTORS: clap_host_posix_fd_support = clap_host_posix_fd_support {
        register_fd: Some(register_fd),
        modify_fd: Some(modify_fd),
        unregister_fd: Some(unregister_fd),
    };
    if id.is_null() {
        return std::ptr::null();
    }
    let id = CStr::from_ptr(id);
    if id == CLAP_EXT_PARAMS {
        (&raw const PARAMS).cast()
    } else if id == CLAP_EXT_STATE {
        (&raw const STATE).cast()
    } else if id == CLAP_EXT_GUI {
        (&raw const GUI).cast()
    } else if id == CLAP_EXT_LATENCY {
        (&raw const LATENCY).cast()
    } else if id == CLAP_EXT_THREAD_CHECK {
        (&raw const THREADS).cast()
    } else if id == CLAP_EXT_TIMER_SUPPORT {
        (&raw const TIMERS).cast()
    } else if id == CLAP_EXT_POSIX_FD_SUPPORT {
        (&raw const DESCRIPTORS).cast()
    } else {
        std::ptr::null()
    }
}

unsafe extern "C" fn ignore(_: *const clap_host) {}
unsafe extern "C" fn request_callback(host: *const clap_host) {
    data(host).callback.store(true, Ordering::Release);
}
unsafe extern "C" fn rescan(host: *const clap_host, _: u32) {
    with_idle(host, |idle| idle.dirty = true);
}
unsafe extern "C" fn clear(_: *const clap_host, _: u32, _: u32) {}
unsafe extern "C" fn mark_dirty(host: *const clap_host) {
    with_idle(host, |idle| idle.dirty = true);
}
unsafe extern "C" fn request_resize(host: *const clap_host, width: u32, height: u32) -> bool {
    with_idle(host, |idle| idle.resize = Some((width, height)));
    true
}
unsafe extern "C" fn request_show(_: *const clap_host) -> bool {
    false
}
unsafe extern "C" fn closed(host: *const clap_host, _: bool) {
    with_idle(host, |idle| idle.closed = true);
}
unsafe extern "C" fn is_main(host: *const clap_host) -> bool {
    std::thread::current().id() == data(host).main
}
unsafe extern "C" fn is_audio(host: *const clap_host) -> bool {
    !is_main(host)
}
unsafe extern "C" fn register_timer(host: *const clap_host, period: u32, id: *mut u32) -> bool {
    let Ok(mut timers) = data(host).timers.lock() else {
        return false;
    };
    let new = timers.iter().map(|t| t.id).max().map_or(0, |id| id + 1);
    timers.push(Timer {
        id: new,
        period: Duration::from_millis(period.into()),
        last: Instant::now(),
    });
    *id = new;
    true
}
unsafe extern "C" fn unregister_timer(host: *const clap_host, id: u32) -> bool {
    data(host)
        .timers
        .lock()
        .map(|mut timers| timers.retain(|t| t.id != id))
        .is_ok()
}
unsafe extern "C" fn register_fd(host: *const clap_host, fd: i32, flags: u32) -> bool {
    data(host)
        .descriptors
        .lock()
        .map(|mut list| list.push((fd, flags)))
        .is_ok()
}
unsafe extern "C" fn modify_fd(host: *const clap_host, fd: i32, flags: u32) -> bool {
    unregister_fd(host, fd) && register_fd(host, fd, flags)
}
unsafe extern "C" fn unregister_fd(host: *const clap_host, fd: i32) -> bool {
    data(host)
        .descriptors
        .lock()
        .map(|mut list| list.retain(|(other, _)| *other != fd))
        .is_ok()
}

/// Buffers and progress of the audio thread.
struct Audio {
    started: bool,
    inputs: Vec<Channels>,
    outputs: Vec<Channels>,
    time: i64,
}

pub struct Clap {
    plugin: *const clap_plugin,
    host: Box<HostData>,
    _host: Box<clap_host>,
    params: *const clap_plugin_params,
    state: *const clap_plugin_state,
    gui: *const clap_plugin_gui,
    timers: *const clap_plugin_timer_support,
    descriptors: *const clap_plugin_posix_fd_support,
    name: String,
    audio: ThreadOnly<Audio>,
    /// Parameter cookies, which speed up the plugin's lookup.
    list: Vec<(Param, usize)>,
}

// SAFETY: CLAP defines which thread may call what; `Instance` follows that.
unsafe impl Send for Clap {}
unsafe impl Sync for Clap {}

impl Clap {
    pub fn load(wanted: &PluginRef) -> Result<Self> {
        let library = Library::open(&wanted.path)?;
        let descriptors = library.descriptors();
        // SAFETY: descriptor strings are valid or null.
        let descriptor = unsafe {
            descriptors
                .iter()
                .find(|d| text(d.id) == wanted.uid)
                .or_else(|| descriptors.iter().find(|d| is_effect(d)))
                .ok_or_else(|| anyhow!("the plugin is not in this file any more"))?
        };
        let data = Box::new(HostData {
            main: std::thread::current().id(),
            callback: AtomicBool::new(false),
            idle: Mutex::default(),
            timers: Mutex::default(),
            descriptors: Mutex::default(),
        });
        let host = Box::new(clap_host {
            clap_version: CLAP_VERSION,
            host_data: (&raw const *data).cast_mut().cast(),
            name: c"Transmogrify".as_ptr(),
            vendor: c"nykouu".as_ptr(),
            url: c"https://github.com/nykouu/transmogrify".as_ptr(),
            version: c"0.1".as_ptr(),
            get_extension: Some(get_extension),
            request_restart: Some(ignore),
            request_process: Some(ignore),
            request_callback: Some(request_callback),
        });
        // SAFETY: the calls follow the order CLAP prescribes, on the main
        // thread; the host outlives the plugin, which is never destroyed.
        unsafe {
            let create = (*library.factory).create_plugin.context("broken plugin")?;
            let plugin = create(library.factory, &*host, descriptor.id);
            if plugin.is_null() || !(*plugin).init.is_some_and(|init| init(plugin)) {
                bail!("the plugin could not start");
            }
            let extension = |id: &CStr| {
                (*plugin)
                    .get_extension
                    .map_or(std::ptr::null(), |get| get(plugin, id.as_ptr()))
            };
            let ports = extension(CLAP_EXT_AUDIO_PORTS).cast::<clap_plugin_audio_ports>();
            let channels = |input: bool| -> Vec<Channels> {
                let Some(ports) = ports.as_ref() else {
                    return vec![Channels::new(2)];
                };
                let (Some(count), Some(get)) = (ports.count, ports.get) else {
                    return Vec::new();
                };
                (0..count(plugin, input))
                    .map(|index| {
                        let mut info: clap_audio_port_info = std::mem::zeroed();
                        get(plugin, index, input, &mut info);
                        Channels::new(info.channel_count as usize)
                    })
                    .collect()
            };
            let audio = Audio {
                started: false,
                inputs: channels(true),
                outputs: channels(false),
                time: 0,
            };
            if audio.inputs.is_empty() || audio.outputs.is_empty() {
                bail!("this plugin does not process sound");
            }
            let mut this = Self {
                plugin,
                params: extension(CLAP_EXT_PARAMS).cast(),
                state: extension(CLAP_EXT_STATE).cast(),
                gui: extension(CLAP_EXT_GUI).cast(),
                timers: extension(CLAP_EXT_TIMER_SUPPORT).cast(),
                descriptors: extension(CLAP_EXT_POSIX_FD_SUPPORT).cast(),
                name: text(descriptor.name),
                host: data,
                _host: host,
                audio: ThreadOnly::new(audio),
                list: Vec::new(),
            };
            this.list = this.read_params();
            let activate = (*plugin).activate.context("broken plugin")?;
            if !activate(plugin, SAMPLE_RATE.into(), 1, MAX_BLOCK as u32) {
                bail!("the plugin could not be activated");
            }
            Ok(this)
        }
    }

    unsafe fn read_params(&self) -> Vec<(Param, usize)> {
        let Some(params) = self.params.as_ref() else {
            return Vec::new();
        };
        let (Some(count), Some(get), Some(value_of)) =
            (params.count, params.get_info, params.get_value)
        else {
            return Vec::new();
        };
        let hidden = CLAP_PARAM_IS_HIDDEN | CLAP_PARAM_IS_READONLY | CLAP_PARAM_IS_BYPASS;
        (0..count(self.plugin))
            .filter_map(|index| {
                let mut info: clap_param_info = std::mem::zeroed();
                if !get(self.plugin, index, &mut info) || info.flags & hidden != 0 {
                    return None;
                }
                let mut value = info.default_value;
                value_of(self.plugin, info.id, &mut value);
                let steps = if info.flags & CLAP_PARAM_IS_STEPPED != 0 {
                    (info.max_value - info.min_value).round().max(1.0) as u32
                } else {
                    0
                };
                let param = Param {
                    id: info.id,
                    name: buffer_text(&info.name),
                    min: info.min_value,
                    max: info.max_value,
                    default: info.default_value,
                    value,
                    steps,
                    text: self.text(info.id, value),
                };
                Some((param, info.cookie as usize))
            })
            .collect()
    }
}

/// Room for events of one block.
struct Events {
    input: Vec<clap_event_param_value>,
}

unsafe extern "C" fn event_count(list: *const clap_input_events) -> u32 {
    let events = &*(*list).ctx.cast::<Events>();
    events.input.len() as u32
}
unsafe extern "C" fn event_at(
    list: *const clap_input_events,
    index: u32,
) -> *const clap_event_header {
    let events = &*(*list).ctx.cast::<Events>();
    events
        .input
        .get(index as usize)
        .map_or(std::ptr::null(), |event| &raw const event.header)
}
unsafe extern "C" fn event_out(
    list: *const clap_output_events,
    event: *const clap_event_header,
) -> bool {
    let host = &*(*list).ctx.cast::<HostData>();
    if (*event).space_id == CLAP_CORE_EVENT_SPACE_ID && (*event).type_ == CLAP_EVENT_PARAM_VALUE {
        let event = &*event.cast::<clap_event_param_value>();
        if let Ok(mut idle) = host.idle.lock() {
            idle.changed.push((event.param_id, event.value));
        }
    }
    true
}

impl Clap {
    fn events(&self, changes: &[(u32, f64)]) -> Events {
        Events {
            input: changes
                .iter()
                .map(|&(id, value)| clap_event_param_value {
                    header: clap_event_header {
                        size: size_of::<clap_event_param_value>() as u32,
                        time: 0,
                        space_id: CLAP_CORE_EVENT_SPACE_ID,
                        type_: CLAP_EVENT_PARAM_VALUE,
                        flags: 0,
                    },
                    param_id: id,
                    cookie: self
                        .list
                        .iter()
                        .find(|(param, _)| param.id == id)
                        .map_or(std::ptr::null_mut(), |(_, cookie)| *cookie as *mut c_void),
                    note_id: -1,
                    port_index: -1,
                    channel: -1,
                    key: -1,
                    value,
                })
                .collect(),
        }
    }
}

impl Instance for Clap {
    fn info(&self) -> PluginInfo {
        // SAFETY: main thread; `gui` is null or valid.
        let has_editor = unsafe {
            self.gui
                .as_ref()
                .and_then(|gui| gui.is_api_supported)
                .is_some_and(|supported| {
                    supported(self.plugin, CLAP_WINDOW_API_X11.as_ptr(), false)
                })
        };
        PluginInfo {
            name: self.name.clone(),
            has_editor,
            // Read again: a saved state may have been loaded since.
            params: unsafe { self.read_params() }
                .into_iter()
                .map(|(param, _)| param)
                .collect(),
        }
    }

    fn process(&self, samples: &mut [f32], changes: &[(u32, f64)]) {
        // SAFETY: called from the audio thread only.
        unsafe {
            let audio = self.audio.get();
            let plugin = &*self.plugin;
            if !audio.started {
                audio.started = plugin
                    .start_processing
                    .is_none_or(|start| start(self.plugin));
            }
            let Some(process) = plugin.process.filter(|_| audio.started) else {
                return;
            };
            audio.inputs[0].fill(samples);
            let buffers = |list: &mut Vec<Channels>| -> Vec<clap_audio_buffer> {
                list.iter_mut()
                    .map(|channels| clap_audio_buffer {
                        data32: channels.pointers.as_mut_ptr(),
                        data64: std::ptr::null_mut(),
                        channel_count: channels.data.len() as u32,
                        latency: 0,
                        constant_mask: 0,
                    })
                    .collect()
            };
            let inputs = buffers(&mut audio.inputs);
            let mut outputs = buffers(&mut audio.outputs);
            let mut events = self.events(changes);
            let in_events = clap_input_events {
                ctx: (&raw mut events).cast(),
                size: Some(event_count),
                get: Some(event_at),
            };
            let out_events = clap_output_events {
                ctx: (&raw const *self.host).cast_mut().cast(),
                try_push: Some(event_out),
            };
            let block = clap_process {
                steady_time: audio.time,
                frames_count: samples.len() as u32,
                transport: std::ptr::null(),
                audio_inputs: inputs.as_ptr(),
                audio_outputs: outputs.as_mut_ptr(),
                audio_inputs_count: inputs.len() as u32,
                audio_outputs_count: outputs.len() as u32,
                in_events: &in_events,
                out_events: &out_events,
            };
            if process(self.plugin, &block) != CLAP_PROCESS_ERROR {
                audio.outputs[0].mix_into(samples);
            }
            audio.time += samples.len() as i64;
        }
    }

    fn text(&self, id: u32, value: f64) -> String {
        // SAFETY: main thread; the buffer is as long as stated.
        unsafe {
            let mut buffer = [0 as c_char; 256];
            let written = self
                .params
                .as_ref()
                .and_then(|params| params.value_to_text)
                .is_some_and(|write| {
                    write(
                        self.plugin,
                        id,
                        value,
                        buffer.as_mut_ptr(),
                        buffer.len() as u32,
                    )
                });
            if written {
                buffer_text(&buffer)
            } else {
                format!("{value:.2}")
            }
        }
    }

    fn save(&self) -> Option<Vec<u8>> {
        unsafe extern "C" fn write(
            stream: *const clap_ostream,
            buffer: *const c_void,
            size: u64,
        ) -> i64 {
            let out = &mut *(*stream).ctx.cast::<Vec<u8>>();
            out.extend_from_slice(std::slice::from_raw_parts(buffer.cast(), size as usize));
            size as i64
        }
        // SAFETY: main thread; the stream lives through the call.
        unsafe {
            let save = self.state.as_ref()?.save?;
            let mut bytes = Vec::<u8>::new();
            let stream = clap_ostream {
                ctx: (&raw mut bytes).cast(),
                write: Some(write),
            };
            save(self.plugin, &stream).then_some(bytes)
        }
    }

    fn load(&self, state: &[u8]) {
        unsafe extern "C" fn read(
            stream: *const clap_istream,
            buffer: *mut c_void,
            size: u64,
        ) -> i64 {
            let rest = &mut *(*stream).ctx.cast::<&[u8]>();
            let count = rest.len().min(size as usize);
            std::ptr::copy_nonoverlapping(rest.as_ptr(), buffer.cast(), count);
            *rest = &rest[count..];
            count as i64
        }
        // SAFETY: main thread; the stream lives through the call.
        unsafe {
            if let Some(load) = self.state.as_ref().and_then(|state| state.load) {
                let mut rest = state;
                let stream = clap_istream {
                    ctx: (&raw mut rest).cast(),
                    read: Some(read),
                };
                load(self.plugin, &stream);
            }
        }
    }

    fn open_editor(&self, parent: u32) -> Result<(u32, u32)> {
        // SAFETY: main thread; the calls follow the order CLAP prescribes.
        unsafe {
            let gui = self.gui.as_ref().context("this plugin has no window")?;
            let api = CLAP_WINDOW_API_X11.as_ptr();
            if !gui
                .create
                .is_some_and(|create| create(self.plugin, api, false))
            {
                bail!("the plugin could not create its window");
            }
            let window = clap_window {
                api,
                specific: clap_window_handle { x11: parent.into() },
            };
            let (mut width, mut height) = (640, 480);
            if let Some(size) = gui.get_size {
                size(self.plugin, &mut width, &mut height);
            }
            if !gui.set_parent.is_some_and(|set| set(self.plugin, &window)) {
                if let Some(destroy) = gui.destroy {
                    destroy(self.plugin);
                }
                bail!("the plugin could not use the window");
            }
            if let Some(show) = gui.show {
                show(self.plugin);
            }
            Ok((width, height))
        }
    }

    fn close_editor(&self) {
        // SAFETY: main thread, after `open_editor`.
        unsafe {
            if let Some(destroy) = self.gui.as_ref().and_then(|gui| gui.destroy) {
                destroy(self.plugin);
            }
        }
    }

    fn idle(&self) -> Idle {
        // SAFETY: main thread. No lock is held while the plugin runs, since
        // it may call back.
        unsafe {
            if self.host.callback.swap(false, Ordering::AcqRel) {
                if let Some(call) = (*self.plugin).on_main_thread {
                    call(self.plugin);
                }
            }
            if let Some(on_timer) = self.timers.as_ref().and_then(|timers| timers.on_timer) {
                let due: Vec<u32> = self
                    .host
                    .timers
                    .lock()
                    .map(|mut timers| {
                        timers
                            .iter_mut()
                            .filter(|timer| timer.last.elapsed() >= timer.period)
                            .map(|timer| {
                                timer.last = Instant::now();
                                timer.id
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                for id in due {
                    on_timer(self.plugin, id);
                }
            }
            if let Some(on_fd) = self.descriptors.as_ref().and_then(|fds| fds.on_fd) {
                let wanted: Vec<(i32, i16)> = self
                    .host
                    .descriptors
                    .lock()
                    .map(|list| {
                        list.iter()
                            .map(|&(fd, flags)| {
                                let mut events = 0;
                                if flags & CLAP_POSIX_FD_READ != 0 {
                                    events |= libc::POLLIN;
                                }
                                if flags & CLAP_POSIX_FD_WRITE != 0 {
                                    events |= libc::POLLOUT;
                                }
                                (fd, events)
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                for (fd, ready) in poll(&wanted) {
                    let mut flags = 0;
                    if ready & libc::POLLIN != 0 {
                        flags |= CLAP_POSIX_FD_READ;
                    }
                    if ready & libc::POLLOUT != 0 {
                        flags |= CLAP_POSIX_FD_WRITE;
                    }
                    if ready & (libc::POLLERR | libc::POLLHUP) != 0 {
                        flags |= CLAP_POSIX_FD_ERROR;
                    }
                    on_fd(self.plugin, fd, flags);
                }
            }
        }
        self.host
            .idle
            .lock()
            .map(|mut idle| std::mem::take(&mut *idle))
            .unwrap_or_default()
    }
}
