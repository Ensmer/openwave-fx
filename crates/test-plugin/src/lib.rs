//! A stereo-only VST3 gain plugin, for openwave-fx's tests. One parameter
//! (gain: normalized 0..1 is a factor of 0..2), saved as its state. Negative
//! values make it crash, see the `CRASH_` constants.

#![cfg(windows)]
#![allow(non_snake_case)]

use std::ffi::{c_char, c_void};
use std::sync::atomic::{AtomicU64, Ordering};

use vst3::Steinberg::Vst::*;
use vst3::Steinberg::*;
use vst3::{Class, ComRef, ComWrapper, uid};

/// The latency it claims, in frames.
pub const LATENCY: u32 = 16;
pub const NAME: &str = "openwave-fx test gain";

/// A state that makes processing fault.
pub const CRASH_PROCESSING: f64 = -1.0;
/// A state that makes processing fault on a thread of the plugin's own.
pub const CRASH_THREAD: f64 = -2.0;
/// A state the processor faults on taking.
pub const CRASH_SET_STATE: f64 = -3.0;

/// A real access violation.
fn fault() {
    unsafe { std::ptr::without_provenance_mut::<u8>(8).write_volatile(1) };
}

/// The plugin's DLL, as this build made it: for tests, run from the build
/// folder.
pub fn dll() -> std::path::PathBuf {
    let exe = std::env::current_exe().expect("the test's path");
    let name = "openwave_fx_test_plugin.dll";
    let mut found = Vec::new();
    for dir in exe.ancestors() {
        found.push(dir.join(name));
        if let Ok(builds) = std::fs::read_dir(dir.join("build").join("openwave-fx-test-plugin")) {
            found.extend(builds.flatten().map(|b| b.path().join("out").join(name)));
        }
    }
    found
        .into_iter()
        .filter_map(|p| Some((std::fs::metadata(&p).ok()?.modified().ok()?, p)))
        .max()
        .map(|(_, p)| p)
        .unwrap_or_else(|| panic!("{name} not built near {}", exe.display()))
}

const PROCESSOR: TUID = uid(0x0BADCAFE, 0x11112222, 0x33334444, 0x55556666);
const CONTROLLER: TUID = uid(0x0BADCAFE, 0x11112222, 0x33334444, 0x77778888);

/// The parameter, shared shape of both halves.
struct Value(AtomicU64);

impl Value {
    fn new() -> Self {
        Value(AtomicU64::new(0.5f64.to_bits()))
    }
    fn get(&self) -> f64 {
        f64::from_bits(self.0.load(Ordering::Relaxed))
    }
    fn set(&self, v: f64) {
        self.0.store(v.to_bits(), Ordering::Relaxed);
    }
    unsafe fn read(&self, stream: *mut IBStream) -> tresult {
        let Some(stream) = (unsafe { ComRef::from_raw(stream) }) else {
            return kInvalidArgument;
        };
        let mut bytes = [0u8; 8];
        let mut n = 0;
        unsafe { stream.read(bytes.as_mut_ptr().cast(), 8, &mut n) };
        if n != 8 {
            return kResultFalse;
        }
        self.set(f64::from_le_bytes(bytes));
        kResultOk
    }
}

struct Processor(Value);

impl Class for Processor {
    type Interfaces = (IComponent, IAudioProcessor);
}

impl IPluginBaseTrait for Processor {
    unsafe fn initialize(&self, _context: *mut FUnknown) -> tresult {
        kResultOk
    }
    unsafe fn terminate(&self) -> tresult {
        kResultOk
    }
}

impl IComponentTrait for Processor {
    unsafe fn getControllerClassId(&self, class_id: *mut TUID) -> tresult {
        unsafe { *class_id = CONTROLLER };
        kResultOk
    }
    unsafe fn setIoMode(&self, _mode: IoMode) -> tresult {
        kResultOk
    }
    unsafe fn getBusCount(&self, kind: MediaType, _dir: BusDirection) -> i32 {
        i32::from(kind as MediaTypes == MediaTypes_::kAudio)
    }
    unsafe fn getBusInfo(
        &self,
        kind: MediaType,
        dir: BusDirection,
        index: i32,
        bus: *mut BusInfo,
    ) -> tresult {
        if kind as MediaTypes != MediaTypes_::kAudio || index != 0 {
            return kInvalidArgument;
        }
        let bus = unsafe { &mut *bus };
        bus.mediaType = kind;
        bus.direction = dir;
        bus.channelCount = 2;
        bus.busType = BusTypes_::kMain as BusType;
        bus.flags = BusInfo_::BusFlags_::kDefaultActive as u32;
        kResultOk
    }
    unsafe fn getRoutingInfo(&self, _in: *mut RoutingInfo, _out: *mut RoutingInfo) -> tresult {
        kNotImplemented
    }
    unsafe fn activateBus(&self, _: MediaType, _: BusDirection, _: i32, _: TBool) -> tresult {
        kResultOk
    }
    unsafe fn setActive(&self, _state: TBool) -> tresult {
        kResultOk
    }
    unsafe fn setState(&self, state: *mut IBStream) -> tresult {
        let result = unsafe { self.0.read(state) };
        if self.0.get() == CRASH_SET_STATE {
            fault();
        }
        result
    }
    unsafe fn getState(&self, state: *mut IBStream) -> tresult {
        let Some(stream) = (unsafe { ComRef::from_raw(state) }) else {
            return kInvalidArgument;
        };
        let mut bytes = self.0.get().to_le_bytes();
        let mut n = 0;
        unsafe { stream.write(bytes.as_mut_ptr().cast(), 8, &mut n) };
        kResultOk
    }
}

impl IAudioProcessorTrait for Processor {
    unsafe fn setBusArrangements(
        &self,
        inputs: *mut SpeakerArrangement,
        num_ins: i32,
        outputs: *mut SpeakerArrangement,
        num_outs: i32,
    ) -> tresult {
        let stereo = num_ins == 1
            && num_outs == 1
            && unsafe { *inputs == SpeakerArr::kStereo && *outputs == SpeakerArr::kStereo };
        if stereo { kResultTrue } else { kResultFalse }
    }
    unsafe fn getBusArrangement(
        &self,
        _dir: BusDirection,
        _index: i32,
        arr: *mut SpeakerArrangement,
    ) -> tresult {
        unsafe { *arr = SpeakerArr::kStereo };
        kResultOk
    }
    unsafe fn canProcessSampleSize(&self, size: i32) -> tresult {
        if size as SymbolicSampleSizes == SymbolicSampleSizes_::kSample32 {
            kResultOk
        } else {
            kResultFalse
        }
    }
    unsafe fn getLatencySamples(&self) -> u32 {
        LATENCY
    }
    unsafe fn setupProcessing(&self, _setup: *mut ProcessSetup) -> tresult {
        kResultOk
    }
    unsafe fn setProcessing(&self, _state: TBool) -> tresult {
        kResultOk
    }
    unsafe fn process(&self, data: *mut ProcessData) -> tresult {
        let data = unsafe { &*data };
        if let Some(changes) = unsafe { ComRef::from_raw(data.inputParameterChanges) } {
            for i in 0..unsafe { changes.getParameterCount() } {
                let queue = unsafe { ComRef::from_raw(changes.getParameterData(i)) };
                let Some(queue) = queue else { continue };
                let (mut offset, mut value) = (0, 0.0);
                let last = unsafe { queue.getPointCount() } - 1;
                if unsafe { queue.getPoint(last, &mut offset, &mut value) } == kResultOk {
                    self.0.set(value);
                }
            }
        }
        if data.numInputs != 1 || data.numOutputs != 1 {
            return kResultFalse;
        }
        if self.0.get() == CRASH_PROCESSING {
            fault();
        } else if self.0.get() == CRASH_THREAD {
            let _ = std::thread::spawn(fault).join();
        }
        let gain = 2.0 * self.0.get() as f32;
        unsafe {
            let (input, output) = (&*data.inputs, &*data.outputs);
            if input.numChannels != 2 || output.numChannels != 2 {
                return kResultFalse;
            }
            for c in 0..2 {
                let src = *input.__field0.channelBuffers32.add(c);
                let dst = *output.__field0.channelBuffers32.add(c);
                for n in 0..data.numSamples as usize {
                    *dst.add(n) = gain * *src.add(n);
                }
            }
        }
        kResultOk
    }
    unsafe fn getTailSamples(&self) -> u32 {
        0
    }
}

struct Controller(Value);

impl Class for Controller {
    type Interfaces = (IEditController,);
}

impl IPluginBaseTrait for Controller {
    unsafe fn initialize(&self, _context: *mut FUnknown) -> tresult {
        kResultOk
    }
    unsafe fn terminate(&self) -> tresult {
        kResultOk
    }
}

impl IEditControllerTrait for Controller {
    unsafe fn setComponentState(&self, state: *mut IBStream) -> tresult {
        unsafe { self.0.read(state) }
    }
    unsafe fn setState(&self, _state: *mut IBStream) -> tresult {
        kResultOk
    }
    unsafe fn getState(&self, _state: *mut IBStream) -> tresult {
        kResultOk
    }
    unsafe fn getParameterCount(&self) -> i32 {
        1
    }
    unsafe fn getParameterInfo(&self, _index: i32, _info: *mut ParameterInfo) -> tresult {
        kNotImplemented
    }
    unsafe fn getParamStringByValue(&self, _: u32, _: f64, _: *mut String128) -> tresult {
        kNotImplemented
    }
    unsafe fn getParamValueByString(&self, _: u32, _: *mut TChar, _: *mut f64) -> tresult {
        kNotImplemented
    }
    unsafe fn normalizedParamToPlain(&self, _id: u32, value: f64) -> f64 {
        value
    }
    unsafe fn plainParamToNormalized(&self, _id: u32, value: f64) -> f64 {
        value
    }
    unsafe fn getParamNormalized(&self, _id: u32) -> f64 {
        self.0.get()
    }
    unsafe fn setParamNormalized(&self, _id: u32, value: f64) -> tresult {
        self.0.set(value);
        kResultOk
    }
    unsafe fn setComponentHandler(&self, _handler: *mut IComponentHandler) -> tresult {
        kResultOk
    }
    unsafe fn createView(&self, _name: *const c_char) -> *mut IPlugView {
        std::ptr::null_mut()
    }
}

struct Factory;

impl Class for Factory {
    type Interfaces = (IPluginFactory,);
}

fn copy(text: &str, to: &mut [c_char]) {
    for (to, from) in to.iter_mut().zip(text.bytes().chain([0])) {
        *to = from as c_char;
    }
}

impl IPluginFactoryTrait for Factory {
    unsafe fn getFactoryInfo(&self, info: *mut PFactoryInfo) -> tresult {
        copy("openwave-fx", unsafe { &mut (*info).vendor });
        kResultOk
    }
    unsafe fn countClasses(&self) -> i32 {
        2
    }
    unsafe fn getClassInfo(&self, index: i32, info: *mut PClassInfo) -> tresult {
        let info = unsafe { &mut *info };
        let (cid, category) = match index {
            0 => (PROCESSOR, "Audio Module Class"),
            1 => (CONTROLLER, "Component Controller Class"),
            _ => return kInvalidArgument,
        };
        info.cid = cid;
        info.cardinality = PClassInfo_::ClassCardinality_::kManyInstances;
        copy(category, &mut info.category);
        copy(NAME, &mut info.name);
        kResultOk
    }
    unsafe fn createInstance(
        &self,
        cid: FIDString,
        iid: FIDString,
        obj: *mut *mut c_void,
    ) -> tresult {
        let instance = match unsafe { *(cid as *const TUID) } {
            PROCESSOR => ComWrapper::new(Processor(Value::new())).to_com_ptr::<FUnknown>(),
            CONTROLLER => ComWrapper::new(Controller(Value::new())).to_com_ptr::<FUnknown>(),
            _ => None,
        };
        let Some(instance) = instance else {
            return kInvalidArgument;
        };
        let ptr = instance.as_ptr();
        unsafe { ((*(*ptr).vtbl).queryInterface)(ptr, iid as *const TUID, obj) }
    }
}

#[unsafe(no_mangle)]
extern "system" fn InitDll() -> bool {
    true
}

#[unsafe(no_mangle)]
extern "system" fn ExitDll() -> bool {
    true
}

#[unsafe(no_mangle)]
extern "system" fn GetPluginFactory() -> *mut IPluginFactory {
    ComWrapper::new(Factory)
        .to_com_ptr::<IPluginFactory>()
        .map_or(std::ptr::null_mut(), |f| f.into_raw())
}
