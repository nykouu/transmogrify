//! VST2 plugins, which is also what yabridge turns Windows VST2 plugins
//! into. The interface is declared here from its publicly known layout.

use std::ffi::{c_char, c_void};
use std::sync::atomic::{AtomicPtr, Ordering};
use std::sync::Mutex;

use anyhow::{bail, Context as _, Result};

use super::{buffer_text, Channels, Idle, Instance, ThreadOnly};
use crate::{Format, Param, PluginInfo, PluginRef, MAX_BLOCK, SAMPLE_RATE};

type Dispatch = unsafe extern "C" fn(*mut Effect, i32, i32, isize, *mut c_void, f32) -> isize;
type HostCallback = unsafe extern "C" fn(*mut Effect, i32, i32, isize, *mut c_void, f32) -> isize;
type ProcessReplacing = unsafe extern "C" fn(*mut Effect, *const *mut f32, *const *mut f32, i32);

#[repr(C)]
struct Effect {
    magic: i32,
    dispatcher: Option<Dispatch>,
    process: *const c_void,
    set_parameter: Option<unsafe extern "C" fn(*mut Effect, i32, f32)>,
    get_parameter: Option<unsafe extern "C" fn(*mut Effect, i32) -> f32>,
    programs: i32,
    params: i32,
    inputs: i32,
    outputs: i32,
    flags: i32,
    reserved: [isize; 2],
    initial_delay: i32,
    unused: [i32; 2],
    ratio: f32,
    object: *mut c_void,
    user: *mut c_void,
    unique_id: i32,
    version: i32,
    process_replacing: Option<ProcessReplacing>,
    process_double: *const c_void,
    future: [u8; 56],
}

const MAGIC: i32 = 0x5673_7450; // "VstP"
const HAS_EDITOR: i32 = 1;
const CAN_REPLACING: i32 = 1 << 4;
const PROGRAM_CHUNKS: i32 = 1 << 5;
const IS_SYNTH: i32 = 1 << 8;

mod op {
    pub const OPEN: i32 = 0;
    pub const PARAM_LABEL: i32 = 6;
    pub const PARAM_DISPLAY: i32 = 7;
    pub const PARAM_NAME: i32 = 8;
    pub const SET_SAMPLE_RATE: i32 = 10;
    pub const SET_BLOCK_SIZE: i32 = 11;
    pub const MAINS_CHANGED: i32 = 12;
    pub const EDIT_GET_RECT: i32 = 13;
    pub const EDIT_OPEN: i32 = 14;
    pub const EDIT_CLOSE: i32 = 15;
    pub const EDIT_IDLE: i32 = 19;
    pub const GET_CHUNK: i32 = 23;
    pub const SET_CHUNK: i32 = 24;
    pub const GET_EFFECT_NAME: i32 = 45;
    pub const GET_VENDOR: i32 = 47;
    pub const GET_PRODUCT: i32 = 48;
    pub const START_PROCESS: i32 = 71;
}

#[repr(C)]
struct Rect {
    top: i16,
    left: i16,
    bottom: i16,
    right: i16,
}

/// The callback has no way to carry a pointer while the plugin starts, but
/// there is only ever one plugin in this process.
static IDLE: Mutex<Idle> = Mutex::new(Idle {
    changed: Vec::new(),
    dirty: false,
    resize: None,
    closed: false,
});
static TIME: AtomicPtr<TimeInfo> = AtomicPtr::new(std::ptr::null_mut());

#[repr(C)]
struct TimeInfo {
    sample_position: f64,
    sample_rate: f64,
    nanoseconds: f64,
    ppq_position: f64,
    tempo: f64,
    bar_start: f64,
    cycle_start: f64,
    cycle_end: f64,
    signature_numerator: i32,
    signature_denominator: i32,
    smpte_offset: i32,
    smpte_rate: i32,
    samples_to_clock: i32,
    flags: i32,
}

unsafe extern "C" fn callback(
    _: *mut Effect,
    opcode: i32,
    index: i32,
    value: isize,
    pointer: *mut c_void,
    option: f32,
) -> isize {
    let copy = |text: &[u8]| {
        if !pointer.is_null() {
            std::ptr::copy_nonoverlapping(text.as_ptr(), pointer.cast(), text.len());
        }
        1
    };
    match opcode {
        // A setting was changed in the plugin's window.
        0 => {
            if let Ok(mut idle) = IDLE.lock() {
                idle.changed.push((index as u32, option.into()));
            }
            0
        }
        // The VST version we speak.
        1 => 2400,
        7 => TIME.load(Ordering::Acquire) as isize,
        15 => {
            if let Ok(mut idle) = IDLE.lock() {
                idle.resize = Some((index.max(1) as u32, value.max(1) as u32));
            }
            1
        }
        16 => SAMPLE_RATE as isize,
        17 => MAX_BLOCK as isize,
        // "Running in the audio thread" is not tracked; say "unknown".
        23 => 0,
        32 => copy(b"nykouu\0"),
        33 => copy(b"Transmogrify\0"),
        34 => 1,
        37 => {
            let asked = super::text(pointer.cast());
            isize::from(matches!(
                asked.as_str(),
                "sizeWindow" | "sendVstTimeInfo" | "supplyIdle"
            ))
        }
        // The display should be refreshed.
        42 => {
            if let Ok(mut idle) = IDLE.lock() {
                idle.dirty = true;
            }
            1
        }
        _ => 0,
    }
}

unsafe fn open(path: &str) -> Result<*mut Effect> {
    let library = libloading::Library::new(path).context("could not open the plugin")?;
    let library = Box::leak(Box::new(library));
    type Main = unsafe extern "C" fn(HostCallback) -> *mut Effect;
    let main: libloading::Symbol<Main> = library
        .get(b"VSTPluginMain\0")
        .or_else(|_| library.get(b"main\0"))
        .context("not a VST plugin")?;
    let effect = main(callback);
    if effect.is_null() || (*effect).magic != MAGIC {
        bail!("the plugin could not start");
    }
    Ok(effect)
}

unsafe fn ask(effect: *mut Effect, opcode: i32, index: i32) -> String {
    // Plugins write more than the 8 or 32 bytes they may.
    let mut buffer = [0 as c_char; 1024];
    call(effect, opcode, index, 0, buffer.as_mut_ptr().cast(), 0.0);
    buffer_text(&buffer)
}

unsafe fn call(
    effect: *mut Effect,
    opcode: i32,
    index: i32,
    value: isize,
    pointer: *mut c_void,
    option: f32,
) -> isize {
    (*effect).dispatcher.map_or(0, |call| {
        call(effect, opcode, index, value, pointer, option)
    })
}

unsafe fn name(effect: *mut Effect, path: &str) -> String {
    [op::GET_EFFECT_NAME, op::GET_PRODUCT]
        .into_iter()
        .map(|opcode| ask(effect, opcode, 0))
        .find(|name| !name.is_empty())
        .unwrap_or_else(|| {
            std::path::Path::new(path)
                .file_stem()
                .map(|stem| stem.to_string_lossy().into_owned())
                .unwrap_or_default()
        })
}

unsafe fn is_effect(effect: *mut Effect) -> bool {
    let effect = &*effect;
    effect.flags & IS_SYNTH == 0 && effect.inputs > 0 && effect.outputs > 0
}

pub fn describe(path: &str) -> Result<Vec<PluginRef>> {
    // SAFETY: runs the plugin's code in a process made for that.
    unsafe {
        let effect = open(path)?;
        if !is_effect(effect) {
            return Ok(Vec::new());
        }
        Ok(vec![PluginRef {
            format: Format::Vst2,
            path: path.to_string(),
            uid: String::new(),
            name: name(effect, path),
            vendor: ask(effect, op::GET_VENDOR, 0),
        }])
    }
}

pub struct Vst2 {
    effect: *mut Effect,
    name: String,
    audio: ThreadOnly<(Channels, Channels)>,
    /// Loading a state while audio runs is not safe in this format.
    busy: Mutex<()>,
}

// SAFETY: see `Instance` for which thread calls what.
unsafe impl Send for Vst2 {}
unsafe impl Sync for Vst2 {}

impl Vst2 {
    pub fn load(wanted: &PluginRef) -> Result<Self> {
        let time = Box::new(TimeInfo {
            sample_position: 0.0,
            sample_rate: SAMPLE_RATE.into(),
            nanoseconds: 0.0,
            ppq_position: 0.0,
            tempo: 120.0,
            bar_start: 0.0,
            cycle_start: 0.0,
            cycle_end: 0.0,
            signature_numerator: 4,
            signature_denominator: 4,
            smpte_offset: 0,
            smpte_rate: 0,
            samples_to_clock: 0,
            // Tempo and time signature are valid.
            flags: (1 << 10) | (1 << 13),
        });
        TIME.store(Box::into_raw(time), Ordering::Release);
        // SAFETY: the calls follow the order hosts use, on the main thread.
        unsafe {
            let effect = open(&wanted.path)?;
            let nothing = std::ptr::null_mut();
            call(effect, op::OPEN, 0, 0, nothing, 0.0);
            if !is_effect(effect) || (*effect).flags & CAN_REPLACING == 0 {
                bail!("this plugin does not process sound");
            }
            call(
                effect,
                op::SET_SAMPLE_RATE,
                0,
                0,
                nothing,
                SAMPLE_RATE as f32,
            );
            call(
                effect,
                op::SET_BLOCK_SIZE,
                0,
                MAX_BLOCK as isize,
                nothing,
                0.0,
            );
            call(effect, op::MAINS_CHANGED, 0, 1, nothing, 0.0);
            call(effect, op::START_PROCESS, 0, 0, nothing, 0.0);
            let channels = |count: i32| Channels::new(count.clamp(0, 64) as usize);
            Ok(Self {
                effect,
                name: name(effect, &wanted.path),
                audio: ThreadOnly::new((channels((*effect).inputs), channels((*effect).outputs))),
                busy: Mutex::new(()),
            })
        }
    }

    fn value(&self, index: i32) -> f64 {
        // SAFETY: the index comes from the plugin.
        unsafe {
            (*self.effect)
                .get_parameter
                .map_or(0.0, |get| get(self.effect, index).into())
        }
    }
}

impl Instance for Vst2 {
    fn info(&self) -> PluginInfo {
        // SAFETY: main thread.
        let (count, flags) = unsafe { ((*self.effect).params, (*self.effect).flags) };
        PluginInfo {
            name: self.name.clone(),
            has_editor: flags & HAS_EDITOR != 0,
            params: (0..count)
                .map(|index| {
                    let value = self.value(index);
                    Param {
                        id: index as u32,
                        // SAFETY: main thread, valid index.
                        name: unsafe { ask(self.effect, op::PARAM_NAME, index) },
                        min: 0.0,
                        max: 1.0,
                        default: value,
                        value,
                        steps: 0,
                        text: self.text(index as u32, value),
                    }
                })
                .filter(|param| !param.name.is_empty())
                .collect(),
        }
    }

    fn process(&self, samples: &mut [f32], changes: &[(u32, f64)]) {
        let Ok(_busy) = self.busy.lock() else {
            return;
        };
        // SAFETY: audio thread; the buffers hold `MAX_BLOCK` samples.
        unsafe {
            let effect = &*self.effect;
            if let Some(set) = effect.set_parameter {
                for &(id, value) in changes {
                    set(self.effect, id as i32, value as f32);
                }
            }
            let (inputs, outputs) = self.audio.get();
            inputs.fill(samples);
            outputs.clear();
            if let Some(process) = effect.process_replacing {
                process(
                    self.effect,
                    inputs.pointers.as_ptr(),
                    outputs.pointers.as_ptr(),
                    samples.len() as i32,
                );
                outputs.mix_into(samples);
            }
        }
    }

    fn text(&self, id: u32, value: f64) -> String {
        // The format can only tell the text of the current value, which the
        // audio thread may not have taken over yet.
        // SAFETY: main thread; a parameter may be set from any thread.
        unsafe {
            if (self.value(id as i32) - value).abs() > 1e-6 {
                if let Some(set) = (*self.effect).set_parameter {
                    set(self.effect, id as i32, value as f32);
                }
            }
            let text = ask(self.effect, op::PARAM_DISPLAY, id as i32);
            let label = ask(self.effect, op::PARAM_LABEL, id as i32);
            if label.is_empty() || text.ends_with(&label) {
                text
            } else {
                format!("{text} {label}")
            }
        }
    }

    fn save(&self) -> Option<Vec<u8>> {
        // SAFETY: main thread; the plugin keeps the chunk until the next call.
        unsafe {
            if (*self.effect).flags & PROGRAM_CHUNKS != 0 {
                let mut chunk: *mut c_void = std::ptr::null_mut();
                let size = call(
                    self.effect,
                    op::GET_CHUNK,
                    0,
                    0,
                    (&raw mut chunk).cast(),
                    0.0,
                );
                if size > 0 && !chunk.is_null() {
                    let bytes = std::slice::from_raw_parts(chunk.cast::<u8>(), size as usize);
                    return Some([b"C", bytes].concat());
                }
            }
            let mut bytes = b"P".to_vec();
            for index in 0..(*self.effect).params {
                bytes.extend((self.value(index) as f32).to_le_bytes());
            }
            Some(bytes)
        }
    }

    fn load(&self, state: &[u8]) {
        let Ok(_busy) = self.busy.lock() else {
            return;
        };
        // SAFETY: main thread, while no audio is processed.
        unsafe {
            match state.split_first() {
                Some((b'C', chunk)) => {
                    let mut chunk = chunk.to_vec();
                    let size = chunk.len() as isize;
                    call(
                        self.effect,
                        op::SET_CHUNK,
                        0,
                        size,
                        chunk.as_mut_ptr().cast(),
                        0.0,
                    );
                }
                Some((b'P', values)) => {
                    if let Some(set) = (*self.effect).set_parameter {
                        let count = (*self.effect).params as usize;
                        for (index, b) in values.chunks_exact(4).take(count).enumerate() {
                            let value = f32::from_le_bytes([b[0], b[1], b[2], b[3]]);
                            set(self.effect, index as i32, value);
                        }
                    }
                }
                _ => {}
            }
        }
    }

    fn open_editor(&self, parent: u32) -> Result<(u32, u32)> {
        // SAFETY: main thread. The size may only be known once it is open.
        unsafe {
            let size = || {
                let mut rect: *const Rect = std::ptr::null();
                call(
                    self.effect,
                    op::EDIT_GET_RECT,
                    0,
                    0,
                    (&raw mut rect).cast(),
                    0.0,
                );
                rect.as_ref()
                    .map(|r| ((r.right - r.left) as u32, (r.bottom - r.top) as u32))
                    .filter(|(width, height)| *width > 0 && *height > 0)
            };
            let before = size();
            call(
                self.effect,
                op::EDIT_OPEN,
                0,
                0,
                parent as usize as *mut c_void,
                0.0,
            );
            size()
                .or(before)
                .context("the plugin could not open its window")
        }
    }

    fn close_editor(&self) {
        // SAFETY: main thread, after `open_editor`.
        unsafe { call(self.effect, op::EDIT_CLOSE, 0, 0, std::ptr::null_mut(), 0.0) };
    }

    fn idle(&self) -> Idle {
        // SAFETY: main thread; harmless while no window is open.
        unsafe { call(self.effect, op::EDIT_IDLE, 0, 0, std::ptr::null_mut(), 0.0) };
        IDLE.lock()
            .map(|mut idle| std::mem::take(&mut *idle))
            .unwrap_or_default()
    }
}
