//! VST3 plugins.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::{c_char, c_void, CStr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context as _, Result};
use vst3::Steinberg::Linux::{
    FileDescriptor, IEventHandler, IEventHandlerTrait, IRunLoop, IRunLoopTrait, ITimerHandler,
    ITimerHandlerTrait, TimerInterval,
};
use vst3::Steinberg::Vst::{
    AudioBusBuffers, AudioBusBuffers__type0,
    BusDirections_::{kInput, kOutput},
    BusInfo, IAttributeList, IAttributeListTrait, IAudioProcessor, IAudioProcessorTrait,
    IComponent, IComponentHandler, IComponentHandlerTrait, IComponentTrait, IConnectionPoint,
    IConnectionPointTrait, IEditController, IEditControllerTrait, IHostApplication,
    IHostApplicationTrait, IMessage, IMessageTrait, IParamValueQueue, IParamValueQueueTrait,
    IParameterChanges, IParameterChangesTrait,
    MediaTypes_::kAudio,
    ParamID, ParamValue, ParameterInfo,
    ParameterInfo_::ParameterFlags_::{kIsBypass, kIsHidden, kIsReadOnly},
    ProcessData,
    ProcessModes_::kRealtime,
    ProcessSetup, String128,
    SymbolicSampleSizes_::kSample32,
    TChar,
};
use vst3::Steinberg::{
    int32, int64, kPlatformTypeX11EmbedWindowID, kResultFalse, kResultOk, kResultTrue, tresult,
    uint32, FIDString, FUnknown, IBStream, IBStreamTrait, IPlugFrame, IPlugFrameTrait, IPlugView,
    IPlugViewTrait, IPluginBaseTrait, IPluginFactory, IPluginFactory2, IPluginFactory2Trait,
    IPluginFactoryTrait, PClassInfo, PClassInfo2, ViewRect, TUID,
};
use vst3::{Class, ComPtr, ComRef, ComWrapper, Interface};

use super::{buffer_text, poll, Channels, Idle, Instance, ThreadOnly};
use crate::{Format, Param, PluginInfo, PluginRef, MAX_BLOCK, SAMPLE_RATE};

/// The shared library inside a `.vst3` bundle (or the file itself).
fn module_path(bundle: &Path) -> Result<PathBuf> {
    if bundle.is_file() {
        return Ok(bundle.to_path_buf());
    }
    let folder = bundle.join(format!("Contents/{}-linux", std::env::consts::ARCH));
    std::fs::read_dir(&folder)
        .with_context(|| format!("no plugin for this system in {}", bundle.display()))?
        .flatten()
        .map(|entry| entry.path())
        .find(|path| path.extension().is_some_and(|e| e == "so"))
        .ok_or_else(|| anyhow!("no plugin in {}", folder.display()))
}

struct Found {
    cid: TUID,
    uid: String,
    name: String,
    vendor: String,
    effect: bool,
}

unsafe fn open(path: &str) -> Result<ComPtr<IPluginFactory>> {
    use libloading::os::unix::Library;
    let module = module_path(Path::new(path))?;
    let library = Library::new(&module).context("could not open the plugin")?;
    let library = Box::leak(Box::new(library));
    if let Ok(entry) = library.get::<unsafe extern "C" fn(*mut c_void) -> bool>(b"ModuleEntry\0") {
        // The entry point wants the raw handle of the library.
        let handle = libc::dlopen(
            std::ffi::CString::new(module.to_string_lossy().as_bytes())?.as_ptr(),
            libc::RTLD_LAZY | libc::RTLD_NOLOAD,
        );
        if !entry(handle) {
            bail!("the plugin could not start");
        }
    }
    let get: libloading::os::unix::Symbol<unsafe extern "system" fn() -> *mut IPluginFactory> =
        library
            .get(b"GetPluginFactory\0")
            .context("not a VST3 plugin")?;
    ComPtr::from_raw(get()).context("the file holds no plugins")
}

fn hex(cid: &TUID) -> String {
    cid.iter()
        .map(|byte| format!("{:02x}", *byte as u8))
        .collect()
}

unsafe fn classes(factory: &ComPtr<IPluginFactory>) -> Vec<Found> {
    let second = factory.cast::<IPluginFactory2>();
    (0..factory.countClasses())
        .filter_map(|index| {
            let mut info: PClassInfo = std::mem::zeroed();
            if factory.getClassInfo(index, &mut info) != kResultOk
                || buffer_text(&info.category) != "Audio Module Class"
            {
                return None;
            }
            let mut more: PClassInfo2 = std::mem::zeroed();
            let more = second
                .as_ref()
                .is_some_and(|f| f.getClassInfo2(index, &mut more) == kResultOk)
                .then_some(more);
            let kinds = more
                .map(|m| buffer_text(&m.subCategories))
                .unwrap_or_default();
            Some(Found {
                cid: info.cid,
                uid: hex(&info.cid),
                name: buffer_text(&info.name),
                vendor: more.map(|m| buffer_text(&m.vendor)).unwrap_or_default(),
                effect: !kinds.contains("Instrument"),
            })
        })
        .collect()
}

pub fn describe(path: &str) -> Result<Vec<PluginRef>> {
    // SAFETY: runs the plugin's code in a process made for that.
    unsafe {
        Ok(classes(&open(path)?)
            .into_iter()
            .filter(|class| class.effect)
            .map(|class| PluginRef {
                format: Format::Vst3,
                path: path.to_string(),
                uid: class.uid,
                name: class.name,
                vendor: class.vendor,
            })
            .collect())
    }
}

// ── Objects offered to plugins ──────────────────────────────────────────────

fn copy_wide(text: &str, to: &mut [TChar]) {
    let room = to.len() - 1;
    let mut length = 0;
    for (slot, unit) in to[..room].iter_mut().zip(text.encode_utf16()) {
        *slot = unit;
        length += 1;
    }
    to[length] = 0;
}

fn wide_text(buffer: &[TChar]) -> String {
    let end = buffer.iter().position(|c| *c == 0).unwrap_or(buffer.len());
    String::from_utf16_lossy(&buffer[..end]).trim().to_string()
}

/// Bytes a plugin reads its state from or writes it to.
struct Stream {
    data: RefCell<(Vec<u8>, usize)>,
}

impl Stream {
    fn new(bytes: &[u8]) -> ComWrapper<Self> {
        ComWrapper::new(Self {
            data: RefCell::new((bytes.to_vec(), 0)),
        })
    }
}

impl Class for Stream {
    type Interfaces = (IBStream,);
}

#[allow(non_snake_case)]
impl IBStreamTrait for Stream {
    unsafe fn read(&self, buffer: *mut c_void, count: int32, done: *mut int32) -> tresult {
        let (bytes, at) = &mut *self.data.borrow_mut();
        let length = bytes.len().saturating_sub(*at).min(count.max(0) as usize);
        std::ptr::copy_nonoverlapping(bytes.as_ptr().add(*at), buffer.cast(), length);
        *at += length;
        if !done.is_null() {
            *done = length as int32;
        }
        kResultOk
    }
    unsafe fn write(&self, buffer: *mut c_void, count: int32, done: *mut int32) -> tresult {
        let (bytes, at) = &mut *self.data.borrow_mut();
        let count = count.max(0) as usize;
        if bytes.len() < *at + count {
            bytes.resize(*at + count, 0);
        }
        std::ptr::copy_nonoverlapping(buffer.cast(), bytes.as_mut_ptr().add(*at), count);
        *at += count;
        if !done.is_null() {
            *done = count as int32;
        }
        kResultOk
    }
    unsafe fn seek(&self, pos: int64, mode: int32, result: *mut int64) -> tresult {
        let (bytes, at) = &mut *self.data.borrow_mut();
        let base = match mode {
            0 => 0,
            1 => *at as int64,
            _ => bytes.len() as int64,
        };
        *at = (base + pos).clamp(0, bytes.len() as int64) as usize;
        if !result.is_null() {
            *result = *at as int64;
        }
        kResultOk
    }
    unsafe fn tell(&self, pos: *mut int64) -> tresult {
        *pos = self.data.borrow().1 as int64;
        kResultOk
    }
}

#[derive(Clone)]
enum Value {
    Int(i64),
    Float(f64),
    Text(Vec<TChar>),
    Bytes(Vec<u8>),
}

/// A bag of values that the two halves of a plugin send each other.
#[derive(Default)]
struct Attributes {
    values: RefCell<HashMap<Vec<u8>, Value>>,
}

impl Class for Attributes {
    type Interfaces = (IAttributeList,);
}

impl Attributes {
    unsafe fn set(&self, id: *const c_char, value: Value) -> tresult {
        let key = CStr::from_ptr(id).to_bytes().to_vec();
        self.values.borrow_mut().insert(key, value);
        kResultOk
    }
    unsafe fn with(&self, id: *const c_char, read: impl FnOnce(&Value) -> bool) -> tresult {
        let values = self.values.borrow();
        match values.get(CStr::from_ptr(id).to_bytes()) {
            Some(value) if read(value) => kResultOk,
            _ => kResultFalse,
        }
    }
}

#[allow(non_snake_case)]
impl IAttributeListTrait for Attributes {
    unsafe fn setInt(&self, id: *const c_char, value: int64) -> tresult {
        self.set(id, Value::Int(value))
    }
    unsafe fn getInt(&self, id: *const c_char, out: *mut int64) -> tresult {
        self.with(id, |value| match value {
            Value::Int(value) => {
                *out = *value;
                true
            }
            _ => false,
        })
    }
    unsafe fn setFloat(&self, id: *const c_char, value: f64) -> tresult {
        self.set(id, Value::Float(value))
    }
    unsafe fn getFloat(&self, id: *const c_char, out: *mut f64) -> tresult {
        self.with(id, |value| match value {
            Value::Float(value) => {
                *out = *value;
                true
            }
            _ => false,
        })
    }
    unsafe fn setString(&self, id: *const c_char, string: *const TChar) -> tresult {
        let length = (0..).take_while(|&i| *string.add(i) != 0).count();
        let text = std::slice::from_raw_parts(string, length + 1).to_vec();
        self.set(id, Value::Text(text))
    }
    unsafe fn getString(&self, id: *const c_char, out: *mut TChar, size: uint32) -> tresult {
        self.with(id, |value| match value {
            Value::Text(text) => {
                let count = text.len().min(size as usize / size_of::<TChar>());
                std::ptr::copy_nonoverlapping(text.as_ptr(), out, count);
                true
            }
            _ => false,
        })
    }
    unsafe fn setBinary(&self, id: *const c_char, data: *const c_void, size: uint32) -> tresult {
        let bytes = std::slice::from_raw_parts(data.cast::<u8>(), size as usize).to_vec();
        self.set(id, Value::Bytes(bytes))
    }
    unsafe fn getBinary(
        &self,
        id: *const c_char,
        data: *mut *const c_void,
        size: *mut uint32,
    ) -> tresult {
        self.with(id, |value| match value {
            Value::Bytes(bytes) => {
                *data = bytes.as_ptr().cast();
                *size = bytes.len() as uint32;
                true
            }
            _ => false,
        })
    }
}

struct Message {
    id: RefCell<Vec<u8>>,
    attributes: ComWrapper<Attributes>,
}

impl Class for Message {
    type Interfaces = (IMessage,);
}

#[allow(non_snake_case)]
impl IMessageTrait for Message {
    unsafe fn getMessageID(&self) -> FIDString {
        self.id.borrow().as_ptr().cast()
    }
    unsafe fn setMessageID(&self, id: FIDString) {
        if !id.is_null() {
            *self.id.borrow_mut() = CStr::from_ptr(id).to_bytes_with_nul().to_vec();
        }
    }
    unsafe fn getAttributes(&self) -> *mut IAttributeList {
        self.attributes
            .as_com_ref::<IAttributeList>()
            .map_or(std::ptr::null_mut(), |list| list.as_ptr())
    }
}

/// The host as plugins see it.
struct Application;

impl Class for Application {
    type Interfaces = (IHostApplication,);
}

#[allow(non_snake_case)]
impl IHostApplicationTrait for Application {
    unsafe fn getName(&self, name: *mut String128) -> tresult {
        copy_wide("Transmogrify", &mut *name);
        kResultOk
    }
    unsafe fn createInstance(
        &self,
        cid: *mut TUID,
        _: *mut TUID,
        object: *mut *mut c_void,
    ) -> tresult {
        let wanted: [u8; 16] = std::mem::transmute(*cid);
        if wanted == IMessage::IID {
            let message = ComWrapper::new(Message {
                id: RefCell::new(vec![0]),
                attributes: ComWrapper::new(Attributes::default()),
            });
            if let Some(pointer) = message.to_com_ptr::<IMessage>() {
                *object = pointer.into_raw().cast();
                return kResultOk;
            }
        } else if wanted == IAttributeList::IID {
            let list = ComWrapper::new(Attributes::default());
            if let Some(pointer) = list.to_com_ptr::<IAttributeList>() {
                *object = pointer.into_raw().cast();
                return kResultOk;
            }
        }
        *object = std::ptr::null_mut();
        kResultFalse
    }
}

struct Timer {
    handler: ComPtr<ITimerHandler>,
    period: Duration,
    last: Instant,
}

/// Receives what happens in the plugin's window, and runs its timers.
#[derive(Default)]
struct Frame {
    idle: Mutex<Idle>,
    timers: RefCell<Vec<Timer>>,
    descriptors: RefCell<Vec<(ComPtr<IEventHandler>, FileDescriptor)>>,
}

impl Class for Frame {
    type Interfaces = (IComponentHandler, IPlugFrame, IRunLoop);
}

#[allow(non_snake_case)]
impl IComponentHandlerTrait for Frame {
    unsafe fn beginEdit(&self, _: ParamID) -> tresult {
        kResultOk
    }
    unsafe fn performEdit(&self, id: ParamID, value: ParamValue) -> tresult {
        if let Ok(mut idle) = self.idle.lock() {
            idle.changed.push((id, value));
        }
        kResultOk
    }
    unsafe fn endEdit(&self, _: ParamID) -> tresult {
        kResultOk
    }
    unsafe fn restartComponent(&self, _: int32) -> tresult {
        if let Ok(mut idle) = self.idle.lock() {
            idle.dirty = true;
        }
        kResultOk
    }
}

#[allow(non_snake_case)]
impl IPlugFrameTrait for Frame {
    unsafe fn resizeView(&self, view: *mut IPlugView, size: *mut ViewRect) -> tresult {
        let (Some(view), Some(rect)) = (ComRef::from_raw(view), size.as_ref()) else {
            return kResultFalse;
        };
        if let Ok(mut idle) = self.idle.lock() {
            idle.resize = Some(extent(rect));
        }
        view.onSize(size)
    }
}

#[allow(non_snake_case)]
impl IRunLoopTrait for Frame {
    unsafe fn registerEventHandler(&self, handler: *mut IEventHandler, fd: i32) -> tresult {
        let Some(handler) = ComRef::from_raw(handler) else {
            return kResultFalse;
        };
        self.descriptors
            .borrow_mut()
            .push((handler.to_com_ptr(), fd));
        kResultOk
    }
    unsafe fn unregisterEventHandler(&self, handler: *mut IEventHandler) -> tresult {
        self.descriptors
            .borrow_mut()
            .retain(|(known, _)| known.as_ptr() != handler);
        kResultOk
    }
    unsafe fn registerTimer(&self, handler: *mut ITimerHandler, period: TimerInterval) -> tresult {
        let Some(handler) = ComRef::from_raw(handler) else {
            return kResultFalse;
        };
        self.timers.borrow_mut().push(Timer {
            handler: handler.to_com_ptr(),
            period: Duration::from_millis(period),
            last: Instant::now(),
        });
        kResultOk
    }
    unsafe fn unregisterTimer(&self, handler: *mut ITimerHandler) -> tresult {
        self.timers
            .borrow_mut()
            .retain(|timer| timer.handler.as_ptr() != handler);
        kResultOk
    }
}

fn extent(rect: &ViewRect) -> (u32, u32) {
    (
        (rect.right - rect.left).max(1) as u32,
        (rect.bottom - rect.top).max(1) as u32,
    )
}

/// One parameter's new value within a block.
#[derive(Default)]
struct Queue {
    id: AtomicU32,
    value: RefCell<Option<f64>>,
}

impl Class for Queue {
    type Interfaces = (IParamValueQueue,);
}

#[allow(non_snake_case)]
impl IParamValueQueueTrait for Queue {
    unsafe fn getParameterId(&self) -> ParamID {
        self.id.load(Ordering::Relaxed)
    }
    unsafe fn getPointCount(&self) -> int32 {
        self.value.borrow().is_some().into()
    }
    unsafe fn getPoint(&self, _: int32, offset: *mut int32, value: *mut ParamValue) -> tresult {
        match *self.value.borrow() {
            Some(current) => {
                *offset = 0;
                *value = current;
                kResultOk
            }
            None => kResultFalse,
        }
    }
    unsafe fn addPoint(&self, _: int32, value: ParamValue, index: *mut int32) -> tresult {
        *self.value.borrow_mut() = Some(value);
        if !index.is_null() {
            *index = 0;
        }
        kResultOk
    }
}

#[derive(Default)]
struct Changes {
    queues: RefCell<Vec<ComWrapper<Queue>>>,
}

impl Class for Changes {
    type Interfaces = (IParameterChanges,);
}

#[allow(non_snake_case)]
impl IParameterChangesTrait for Changes {
    unsafe fn getParameterCount(&self) -> int32 {
        self.queues.borrow().len() as int32
    }
    unsafe fn getParameterData(&self, index: int32) -> *mut IParamValueQueue {
        self.queues
            .borrow()
            .get(index as usize)
            .and_then(|queue| queue.as_com_ref::<IParamValueQueue>())
            .map_or(std::ptr::null_mut(), |queue| queue.as_ptr())
    }
    unsafe fn addParameterData(
        &self,
        id: *const ParamID,
        index: *mut int32,
    ) -> *mut IParamValueQueue {
        let position = {
            let mut queues = self.queues.borrow_mut();
            let known = queues
                .iter()
                .position(|queue| queue.id.load(Ordering::Relaxed) == *id);
            known.unwrap_or_else(|| {
                queues.push(ComWrapper::new(Queue {
                    id: AtomicU32::new(*id),
                    value: RefCell::new(None),
                }));
                queues.len() - 1
            })
        };
        if !index.is_null() {
            *index = position as int32;
        }
        self.getParameterData(position as int32)
    }
}

// ── Running a plugin ────────────────────────────────────────────────────────

struct Audio {
    inputs: Vec<Channels>,
    outputs: Vec<Channels>,
}

pub struct Vst3 {
    name: String,
    component: ComPtr<IComponent>,
    processor: ComPtr<IAudioProcessor>,
    controller: Option<ComPtr<IEditController>>,
    frame: ComWrapper<Frame>,
    view: RefCell<Option<ComPtr<IPlugView>>>,
    audio: ThreadOnly<Audio>,
}

// SAFETY: see `Instance` for which thread calls what.
unsafe impl Send for Vst3 {}
unsafe impl Sync for Vst3 {}

unsafe fn create<I: Interface>(factory: &ComPtr<IPluginFactory>, cid: &TUID) -> Option<ComPtr<I>> {
    let mut object: *mut c_void = std::ptr::null_mut();
    let result = factory.createInstance(cid.as_ptr(), I::IID.as_ptr().cast(), &mut object);
    (result == kResultOk)
        .then(|| ComPtr::from_raw(object.cast::<I>()))
        .flatten()
}

impl Vst3 {
    pub fn load(wanted: &PluginRef) -> Result<Self> {
        // SAFETY: the calls follow the order VST3 prescribes, on the main
        // thread. The factory and host objects are leaked on purpose: the
        // process ends with the plugin.
        unsafe {
            let factory = Box::leak(Box::new(open(&wanted.path)?));
            let classes = classes(factory);
            let class = classes
                .iter()
                .find(|class| class.uid == wanted.uid)
                .or_else(|| classes.iter().find(|class| class.effect))
                .context("the plugin is not in this file any more")?;
            let application = Box::leak(Box::new(ComWrapper::new(Application)));
            let context = application
                .as_com_ref::<IHostApplication>()
                .map_or(std::ptr::null_mut(), |host| {
                    host.as_ptr().cast::<FUnknown>()
                });

            let component: ComPtr<IComponent> =
                create(factory, &class.cid).context("the plugin could not start")?;
            if component.initialize(context) != kResultOk {
                bail!("the plugin could not start");
            }
            let processor = component
                .cast::<IAudioProcessor>()
                .context("this plugin does not process sound")?;

            // Settings live in the same object or in one of their own.
            let controller = match component.cast::<IEditController>() {
                Some(controller) => Some(controller),
                None => {
                    let mut cid: TUID = [0; 16];
                    let known = component.getControllerClassId(&mut cid) == kResultOk;
                    let controller = known
                        .then(|| create::<IEditController>(factory, &cid))
                        .flatten()
                        .filter(|controller| controller.initialize(context) == kResultOk);
                    if let Some(controller) = &controller {
                        let a = component.cast::<IConnectionPoint>();
                        let b = controller.cast::<IConnectionPoint>();
                        if let (Some(a), Some(b)) = (a, b) {
                            a.connect(b.as_ptr());
                            b.connect(a.as_ptr());
                        }
                    }
                    controller
                }
            };
            let frame = ComWrapper::new(Frame::default());
            if let Some(controller) = &controller {
                if let Some(handler) = frame.as_com_ref::<IComponentHandler>() {
                    controller.setComponentHandler(handler.as_ptr());
                }
                // The settings side starts from the sound side's values.
                let stream = Stream::new(&[]);
                if let Some(pointer) = stream.as_com_ref::<IBStream>() {
                    if component.getState(pointer.as_ptr()) == kResultOk {
                        stream.data.borrow_mut().1 = 0;
                        controller.setComponentState(pointer.as_ptr());
                    }
                }
            }

            let mut setup = ProcessSetup {
                processMode: kRealtime as int32,
                symbolicSampleSize: kSample32 as int32,
                maxSamplesPerBlock: MAX_BLOCK as int32,
                sampleRate: SAMPLE_RATE.into(),
            };
            processor.setupProcessing(&mut setup);
            let buses = |direction| -> Vec<Channels> {
                (0..component.getBusCount(kAudio as int32, direction))
                    .map(|index| {
                        let mut info: BusInfo = std::mem::zeroed();
                        component.getBusInfo(kAudio as int32, direction, index, &mut info);
                        // Only the main bus is used; others get silence.
                        component.activateBus(
                            kAudio as int32,
                            direction,
                            index,
                            (index == 0).into(),
                        );
                        Channels::new(info.channelCount.clamp(0, 64) as usize)
                    })
                    .collect()
            };
            let audio = Audio {
                inputs: buses(kInput as int32),
                outputs: buses(kOutput as int32),
            };
            if audio.inputs.is_empty() || audio.outputs.is_empty() {
                bail!("this plugin does not process sound");
            }
            if component.setActive(1) != kResultOk {
                bail!("the plugin could not be activated");
            }
            processor.setProcessing(1);
            Ok(Self {
                name: class.name.clone(),
                component,
                processor,
                controller,
                frame,
                view: RefCell::new(None),
                audio: ThreadOnly::new(audio),
            })
        }
    }

    unsafe fn read_state(&self, get: impl FnOnce(*mut IBStream) -> tresult) -> Vec<u8> {
        let stream = Stream::new(&[]);
        let ok = stream
            .as_com_ref::<IBStream>()
            .is_some_and(|pointer| get(pointer.as_ptr()) == kResultOk);
        if ok {
            std::mem::take(&mut stream.data.borrow_mut().0)
        } else {
            Vec::new()
        }
    }
}

fn changes_for(changes: &[(u32, f64)]) -> ComWrapper<Changes> {
    ComWrapper::new(Changes {
        queues: RefCell::new(
            changes
                .iter()
                .map(|&(id, value)| {
                    ComWrapper::new(Queue {
                        id: AtomicU32::new(id),
                        value: RefCell::new(Some(value)),
                    })
                })
                .collect(),
        ),
    })
}

impl Instance for Vst3 {
    fn info(&self) -> PluginInfo {
        // SAFETY: main thread.
        unsafe {
            let mut params = Vec::new();
            let mut has_editor = false;
            if let Some(controller) = &self.controller {
                for index in 0..controller.getParameterCount() {
                    let mut info: ParameterInfo = std::mem::zeroed();
                    let hidden = (kIsHidden | kIsReadOnly | kIsBypass) as int32;
                    if controller.getParameterInfo(index, &mut info) != kResultOk
                        || info.flags & hidden != 0
                    {
                        continue;
                    }
                    let value = controller.getParamNormalized(info.id);
                    params.push(Param {
                        id: info.id,
                        name: wide_text(&info.title),
                        min: 0.0,
                        max: 1.0,
                        default: info.defaultNormalizedValue,
                        value,
                        steps: info.stepCount.max(0) as u32,
                        text: self.text(info.id, value),
                    });
                }
                if let Some(view) = ComPtr::from_raw(controller.createView(c"editor".as_ptr())) {
                    has_editor =
                        view.isPlatformTypeSupported(kPlatformTypeX11EmbedWindowID) == kResultTrue;
                }
            }
            PluginInfo {
                name: self.name.clone(),
                has_editor,
                params,
            }
        }
    }

    fn process(&self, samples: &mut [f32], changes: &[(u32, f64)]) {
        // SAFETY: audio thread; the buffers hold `MAX_BLOCK` samples.
        unsafe {
            let audio = self.audio.get();
            audio.inputs[0].fill(samples);
            let buffers = |list: &mut Vec<Channels>| -> Vec<AudioBusBuffers> {
                list.iter_mut()
                    .map(|channels| AudioBusBuffers {
                        numChannels: channels.data.len() as int32,
                        silenceFlags: 0,
                        __field0: AudioBusBuffers__type0 {
                            channelBuffers32: channels.pointers.as_mut_ptr(),
                        },
                    })
                    .collect()
            };
            let mut inputs = buffers(&mut audio.inputs);
            let mut outputs = buffers(&mut audio.outputs);
            let incoming = changes_for(changes);
            let outgoing = changes_for(&[]);
            let pointer = |list: &ComWrapper<Changes>| {
                list.as_com_ref::<IParameterChanges>()
                    .map_or(std::ptr::null_mut(), |list| list.as_ptr())
            };
            let mut data = ProcessData {
                processMode: kRealtime as int32,
                symbolicSampleSize: kSample32 as int32,
                numSamples: samples.len() as int32,
                numInputs: inputs.len() as int32,
                numOutputs: outputs.len() as int32,
                inputs: inputs.as_mut_ptr(),
                outputs: outputs.as_mut_ptr(),
                inputParameterChanges: pointer(&incoming),
                outputParameterChanges: pointer(&outgoing),
                inputEvents: std::ptr::null_mut(),
                outputEvents: std::ptr::null_mut(),
                processContext: std::ptr::null_mut(),
            };
            if self.processor.process(&mut data) == kResultOk {
                audio.outputs[0].mix_into(samples);
            }
        }
    }

    fn set_param(&self, id: u32, value: f64) {
        if let Some(controller) = &self.controller {
            // SAFETY: main thread.
            unsafe { controller.setParamNormalized(id, value) };
        }
    }

    fn text(&self, id: u32, value: f64) -> String {
        let mut buffer: String128 = [0; 128];
        // SAFETY: main thread; the buffer has the size the format prescribes.
        let written = self.controller.as_ref().is_some_and(|controller| unsafe {
            controller.getParamStringByValue(id, value, &mut buffer) == kResultOk
        });
        if written {
            wide_text(&buffer)
        } else {
            format!("{value:.2}")
        }
    }

    fn save(&self) -> Option<Vec<u8>> {
        // SAFETY: main thread.
        unsafe {
            let sound = self.read_state(|stream| self.component.getState(stream));
            let settings = match &self.controller {
                Some(controller) => self.read_state(|stream| controller.getState(stream)),
                None => Vec::new(),
            };
            let mut bytes = (sound.len() as u32).to_le_bytes().to_vec();
            bytes.extend(sound);
            bytes.extend(settings);
            Some(bytes)
        }
    }

    fn load(&self, state: &[u8]) {
        let Some((length, rest)) = state.split_first_chunk::<4>() else {
            return;
        };
        let length = (u32::from_le_bytes(*length) as usize).min(rest.len());
        let (sound, settings) = rest.split_at(length);
        // SAFETY: main thread, before audio is processed.
        unsafe {
            let give = |bytes: &[u8], set: &dyn Fn(*mut IBStream) -> tresult| {
                if let Some(stream) = Stream::new(bytes).as_com_ref::<IBStream>() {
                    set(stream.as_ptr());
                }
            };
            if !sound.is_empty() {
                give(sound, &|stream| self.component.setState(stream));
            }
            if let Some(controller) = &self.controller {
                if !sound.is_empty() {
                    give(sound, &|stream| controller.setComponentState(stream));
                }
                if !settings.is_empty() {
                    give(settings, &|stream| controller.setState(stream));
                }
            }
        }
    }

    fn open_editor(&self, parent: u32) -> Result<(u32, u32)> {
        // SAFETY: main thread; the calls follow the order VST3 prescribes.
        unsafe {
            let controller = self
                .controller
                .as_ref()
                .context("this plugin has no window")?;
            let view = ComPtr::from_raw(controller.createView(c"editor".as_ptr()))
                .context("this plugin has no window")?;
            if let Some(frame) = self.frame.as_com_ref::<IPlugFrame>() {
                view.setFrame(frame.as_ptr());
            }
            let mut rect: ViewRect = std::mem::zeroed();
            view.getSize(&mut rect);
            let window = parent as usize as *mut c_void;
            if view.attached(window, kPlatformTypeX11EmbedWindowID) != kResultOk {
                view.setFrame(std::ptr::null_mut());
                bail!("the plugin could not use the window");
            }
            view.getSize(&mut rect);
            *self.view.borrow_mut() = Some(view);
            Ok(extent(&rect))
        }
    }

    fn close_editor(&self) {
        if let Some(view) = self.view.borrow_mut().take() {
            // SAFETY: main thread, after `open_editor`.
            unsafe {
                view.setFrame(std::ptr::null_mut());
                view.removed();
            }
        }
    }

    fn idle(&self) -> Idle {
        // SAFETY: main thread. Nothing stays borrowed while handlers run,
        // since they may register or remove others.
        unsafe {
            let due: Vec<ComPtr<ITimerHandler>> = self
                .frame
                .timers
                .borrow_mut()
                .iter_mut()
                .filter(|timer| timer.last.elapsed() >= timer.period)
                .map(|timer| {
                    timer.last = Instant::now();
                    timer.handler.clone()
                })
                .collect();
            for handler in due {
                handler.onTimer();
            }
            let descriptors = self.frame.descriptors.borrow().clone();
            let wanted: Vec<(i32, i16)> = descriptors
                .iter()
                .map(|(_, fd)| (*fd, libc::POLLIN))
                .collect();
            for (ready, _) in poll(&wanted) {
                for (handler, _) in descriptors.iter().filter(|(_, fd)| *fd == ready) {
                    handler.onFDIsSet(ready);
                }
            }
        }
        self.frame
            .idle
            .lock()
            .map(|mut idle| std::mem::take(&mut *idle))
            .unwrap_or_default()
    }
}
