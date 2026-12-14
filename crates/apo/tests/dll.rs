//! Loads the built DLL and drives it the way Windows' audio engine does,
//! without installing it: class factory, Initialize with an endpoint property
//! store, format negotiation, LockForProcess, APOProcess, live config changes.

#![cfg(windows)]
#![allow(non_snake_case)]

use std::ffi::c_void;
use std::mem::{ManuallyDrop, size_of};
use std::path::PathBuf;
use std::sync::atomic::{AtomicPtr, AtomicU32, Ordering};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::Media::Audio::Apo::*;
use windows::Win32::Media::Audio::{PKEY_AudioEndpoint_GUID, WAVEFORMATEX};
use windows::Win32::System::Com::StructuredStorage::{
    PROPVARIANT, PROPVARIANT_0, PROPVARIANT_0_0, PROPVARIANT_0_0_0,
};
use windows::Win32::System::Com::{CoTaskMemAlloc, CoTaskMemFree, IClassFactory};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::System::Variant::VT_LPWSTR;
use windows::Win32::UI::Shell::PropertiesSystem::{IPropertyStore, PSCreateMemoryPropertyStore};
use windows::core::{
    BOOL, GUID, HRESULT, HSTRING, IUnknown, IUnknown_Vtbl, Interface, PWSTR, Ref, Result,
    implement, s,
};

use openwave_fx_apo::CLSID;

const GUID_TEXT: &str = "{9FE3D5EE-C1EC-4058-A34C-FA51F3F42F9B}";
const ID: &str = "{0.0.1.00000000}.{9fe3d5ee-c1ec-4058-a34c-fa51f3f42f9b}";
const RATE: f32 = 48000.0;
const CHANNELS: usize = 2;
const FRAMES: usize = 480;

#[implement(IAudioMediaType)]
struct MediaType {
    format: UNCOMPRESSEDAUDIOFORMAT,
    wave: std::sync::Mutex<Box<WAVEFORMATEX>>,
}

impl MediaType {
    fn create(subtype: GUID, bits: u32, channels: usize) -> IAudioMediaType {
        let format = UNCOMPRESSEDAUDIOFORMAT {
            guidFormatType: subtype,
            dwSamplesPerFrame: channels as u32,
            dwBytesPerSampleContainer: bits / 8,
            dwValidBitsPerSample: bits,
            fFramesPerSecond: RATE,
            dwChannelMask: 3,
        };
        let block = (bits / 8) as u16 * channels as u16;
        let wave = WAVEFORMATEX {
            wFormatTag: 3, // WAVE_FORMAT_IEEE_FLOAT
            nChannels: channels as u16,
            nSamplesPerSec: RATE as u32,
            nAvgBytesPerSec: RATE as u32 * block as u32,
            nBlockAlign: block,
            wBitsPerSample: bits as u16,
            cbSize: 0,
        };
        MediaType {
            format,
            wave: std::sync::Mutex::new(Box::new(wave)),
        }
        .into()
    }
}

impl IAudioMediaType_Impl for MediaType_Impl {
    fn IsCompressedFormat(&self) -> Result<BOOL> {
        Ok(false.into())
    }
    fn IsEqual(&self, _other: Ref<IAudioMediaType>) -> Result<u32> {
        Ok(0)
    }
    fn GetAudioFormat(&self) -> *mut WAVEFORMATEX {
        // The format lives as long as the object.
        &mut **self.wave.lock().unwrap() as *mut WAVEFORMATEX
    }
    fn GetUncompressedAudioFormat(&self, out: *mut UNCOMPRESSEDAUDIOFORMAT) -> Result<()> {
        unsafe { *out = self.format };
        Ok(())
    }
}

const FLOAT: GUID = GUID::from_u128(0x00000003_0000_0010_8000_00aa00389b71);
const PCM: GUID = GUID::from_u128(0x00000001_0000_0010_8000_00aa00389b71);

type GetClassObject =
    unsafe extern "system" fn(*const GUID, *const GUID, *mut *mut c_void) -> HRESULT;

/// This run's folder for the config and the filter's log, set before any
/// test creates the filter, so nothing reaches the real ones in ProgramData.
fn test_dir() -> &'static PathBuf {
    static DIR: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    DIR.get_or_init(|| {
        let dir = std::env::temp_dir().join(format!("openwave-fx-dll-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // SAFETY: once, before any test in this binary loads the DLL.
        unsafe {
            std::env::set_var(
                openwave_fx_control::config::CONFIG_ENV,
                dir.join("config.toml"),
            )
        };
        dir
    })
}

/// The class factory, through the DLL's own exports.
fn factory() -> IClassFactory {
    test_dir();
    // Next to the test (deps/), in the profile folder further up, or in a
    // build folder of its own (build/openwave-fx-apo/<hash>/out), depending
    // on cargo's build-dir layout: the newest is this build's, as copies in
    // the profile folder are only refreshed by `cargo build`.
    let exe = std::env::current_exe().unwrap();
    let mut found: Vec<PathBuf> = Vec::new();
    for dir in exe.ancestors() {
        found.push(dir.join("openwave_fx_apo.dll"));
        if let Ok(builds) = std::fs::read_dir(dir.join("build").join("openwave-fx-apo")) {
            found.extend(
                builds
                    .flatten()
                    .map(|b| b.path().join("out").join("openwave_fx_apo.dll")),
            );
        }
    }
    let dll = found
        .into_iter()
        .filter_map(|p| Some((std::fs::metadata(&p).ok()?.modified().ok()?, p)))
        .max()
        .map(|(_, p)| p)
        .unwrap_or_else(|| panic!("openwave_fx_apo.dll not built near {}", exe.display()));
    let module = unsafe { LoadLibraryW(&HSTRING::from(dll.as_os_str())) }.unwrap();
    let proc = unsafe { GetProcAddress(module, s!("DllGetClassObject")) }.expect("export");
    assert!(unsafe { GetProcAddress(module, s!("DllCanUnloadNow")) }.is_some());
    let get: GetClassObject = unsafe { std::mem::transmute(proc) };

    let mut factory: *mut c_void = std::ptr::null_mut();
    let wrong = GUID::from_u128(1);
    let hr = unsafe { get(&wrong, &IClassFactory::IID, &mut factory) };
    assert_eq!(hr, windows::Win32::Foundation::CLASS_E_CLASSNOTAVAILABLE);
    unsafe { get(&CLSID, &IClassFactory::IID, &mut factory) }.unwrap();
    unsafe { IClassFactory::from_raw(factory) }
}

/// The APO, stand-alone.
fn create() -> IAudioProcessingObject {
    unsafe { factory().CreateInstance(None) }.unwrap()
}

/// A property store with the endpoint GUID, as the audio engine passes it.
fn endpoint_properties() -> IPropertyStore {
    let mut store: *mut c_void = std::ptr::null_mut();
    unsafe { PSCreateMemoryPropertyStore(&IPropertyStore::IID, &mut store) }.unwrap();
    let store = unsafe { IPropertyStore::from_raw(store) };
    // A PROPVARIANT owns its string as COM memory, and the memory store keeps
    // it rather than copying: allocate it the COM way and hand it over.
    let wide: Vec<u16> = GUID_TEXT.encode_utf16().chain([0]).collect();
    let text = unsafe { CoTaskMemAlloc(wide.len() * 2) } as *mut u16;
    assert!(!text.is_null());
    unsafe { text.copy_from_nonoverlapping(wide.as_ptr(), wide.len()) };
    let value = PROPVARIANT {
        Anonymous: PROPVARIANT_0 {
            Anonymous: ManuallyDrop::new(PROPVARIANT_0_0 {
                vt: VT_LPWSTR,
                Anonymous: PROPVARIANT_0_0_0 {
                    pwszVal: PWSTR(text),
                },
                ..Default::default()
            }),
        },
    };
    let key: PROPERTYKEY = PKEY_AudioEndpoint_GUID;
    unsafe { store.SetValue(&key, &value) }.unwrap();
    store
}

fn write_config(path: &PathBuf, gain: f32) {
    std::fs::write(
        path,
        format!("[[mic]]\nid = \"{ID}\"\n\n[[mic.effect]]\ntype = \"gain\"\ngain = {gain}\n"),
    )
    .unwrap();
}

struct Block {
    buffer: Vec<f32>,
}

impl Block {
    /// Runs one block of `value` through the APO in place; the first output.
    fn run(
        &mut self,
        rt: &IAudioProcessingObjectRT,
        value: f32,
        flags: APO_BUFFER_FLAGS,
    ) -> (f32, APO_BUFFER_FLAGS) {
        self.buffer.fill(value);
        let mut conn = APO_CONNECTION_PROPERTY {
            pBuffer: self.buffer.as_mut_ptr() as usize,
            u32ValidFrameCount: FRAMES as u32,
            u32BufferFlags: flags,
            u32Signature: 0,
        };
        let input: *const APO_CONNECTION_PROPERTY = &conn;
        let mut output: *mut APO_CONNECTION_PROPERTY = &mut conn;
        unsafe { rt.APOProcess(1, &input, 1, &mut output) };
        (self.buffer[0], conn.u32BufferFlags)
    }
}

#[test]
fn runs_effects_from_the_config_like_the_audio_engine() {
    let dir = test_dir();
    let config = dir.join("config.toml");
    write_config(&config, 6.0206);

    let apo = create();
    let reg = unsafe { apo.GetRegistrationProperties() }.unwrap();
    unsafe {
        assert_eq!((*reg).clsid, CLSID);
        assert_eq!((*reg).u32MaxInputConnections, 1);
        CoTaskMemFree(Some(reg as *const c_void));
    }
    assert!(apo.cast::<IAudioSystemEffects>().is_ok());
    assert!(apo.cast::<IAudioSystemEffects2>().is_ok());

    // Initialize with the endpoint, as the audio engine does.
    let props = endpoint_properties();
    let init = APOInitSystemEffects2 {
        APOInit: APOInitBaseStruct {
            cbSize: size_of::<APOInitSystemEffects2>() as u32,
            clsid: CLSID,
        },
        pAPOEndpointProperties: ManuallyDrop::new(Some(props.clone())),
        ..Default::default()
    };
    unsafe {
        apo.Initialize(std::slice::from_raw_parts(
            &init as *const _ as *const u8,
            init.APOInit.cbSize as usize,
        ))
    }
    .unwrap();
    assert_eq!(
        unsafe { apo.Initialize(&[]) }.unwrap_err().code(),
        APOERR_ALREADY_INITIALIZED
    );

    // Formats: float only, same rate on both sides.
    let float = MediaType::create(FLOAT, 32, CHANNELS);
    let pcm = MediaType::create(PCM, 16, CHANNELS);
    let mono = MediaType::create(FLOAT, 32, 1);
    assert!(unsafe { apo.IsInputFormatSupported(None, &float) }.is_ok());
    assert!(unsafe { apo.IsOutputFormatSupported(&float, &float) }.is_ok());
    assert_eq!(
        unsafe { apo.IsInputFormatSupported(None, &pcm) }
            .unwrap_err()
            .code(),
        APOERR_FORMAT_NOT_SUPPORTED
    );
    // Other channels out are fine: a stereo app on a mono mic.
    assert!(unsafe { apo.IsOutputFormatSupported(&float, &mono) }.is_ok());

    // Lock for processing.
    let mut block = Block {
        buffer: vec![0.0; FRAMES * CHANNELS],
    };
    let descriptor = |t: &IAudioMediaType| APO_CONNECTION_DESCRIPTOR {
        Type: APO_CONNECTION_BUFFER_TYPE_EXTERNAL,
        pBuffer: block.buffer.as_ptr() as usize,
        u32MaxFrameCount: FRAMES as u32,
        pFormat: ManuallyDrop::new(Some(t.clone())),
        u32Signature: 0,
    };
    let (din, dout) = (descriptor(&float), descriptor(&float));
    let config_iface: IAudioProcessingObjectConfiguration = apo.cast().unwrap();
    let (pin, pout): (
        *const APO_CONNECTION_DESCRIPTOR,
        *const APO_CONNECTION_DESCRIPTOR,
    ) = (&din, &dout);
    unsafe { config_iface.LockForProcess(&[pin], &[pout]) }.unwrap();
    assert_eq!(
        unsafe { apo.GetInputChannelCount() }.unwrap(),
        CHANNELS as u32
    );
    assert_eq!(unsafe { apo.GetLatency() }.unwrap(), 0);

    let rt: IAudioProcessingObjectRT = apo.cast().unwrap();
    assert_eq!(unsafe { rt.CalcInputFrames(480) }, 480);
    let (out, flags) = block.run(&rt, 0.25, BUFFER_VALID);
    assert!((out - 0.5).abs() < 1e-3, "+6 dB from the config: {out}");
    assert_eq!(flags, BUFFER_VALID);
    let (out, _) = block.run(&rt, 0.25, BUFFER_SILENT);
    assert_eq!(out, 0.0, "silence stays silent");

    // A change to the file reaches the running stream.
    write_config(&config, -6.0206);
    let start = Instant::now();
    let mut out = 0.0;
    while start.elapsed() < Duration::from_secs(5) {
        out = block.run(&rt, 0.25, BUFFER_VALID).0;
        if (out - 0.125).abs() < 1e-3 {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!((out - 0.125).abs() < 1e-3, "-6 dB after the change: {out}");

    unsafe { config_iface.UnlockForProcess() }.unwrap();
    assert_eq!(
        unsafe { config_iface.UnlockForProcess() }
            .unwrap_err()
            .code(),
        APOERR_ALREADY_UNLOCKED
    );
    // A stereo app on a mono mic: mono in, stereo out, effects included.
    let mut mono_in = vec![0.25f32; FRAMES];
    let mut stereo_out = vec![0.0f32; FRAMES * 2];
    let stereo = MediaType::create(FLOAT, 32, 2);
    let din2 = APO_CONNECTION_DESCRIPTOR {
        Type: APO_CONNECTION_BUFFER_TYPE_EXTERNAL,
        pBuffer: mono_in.as_ptr() as usize,
        u32MaxFrameCount: FRAMES as u32,
        pFormat: ManuallyDrop::new(Some(mono.clone())),
        u32Signature: 0,
    };
    let dout2 = APO_CONNECTION_DESCRIPTOR {
        Type: APO_CONNECTION_BUFFER_TYPE_EXTERNAL,
        pBuffer: stereo_out.as_ptr() as usize,
        u32MaxFrameCount: FRAMES as u32,
        pFormat: ManuallyDrop::new(Some(stereo.clone())),
        u32Signature: 0,
    };
    let (pin2, pout2): (
        *const APO_CONNECTION_DESCRIPTOR,
        *const APO_CONNECTION_DESCRIPTOR,
    ) = (&din2, &dout2);
    unsafe { config_iface.LockForProcess(&[pin2], &[pout2]) }.unwrap();
    let input = APO_CONNECTION_PROPERTY {
        pBuffer: mono_in.as_mut_ptr() as usize,
        u32ValidFrameCount: FRAMES as u32,
        u32BufferFlags: BUFFER_VALID,
        u32Signature: 0,
    };
    let mut output = APO_CONNECTION_PROPERTY {
        pBuffer: stereo_out.as_mut_ptr() as usize,
        ..Default::default()
    };
    let pi: *const APO_CONNECTION_PROPERTY = &input;
    let mut po: *mut APO_CONNECTION_PROPERTY = &mut output;
    unsafe { rt.APOProcess(1, &pi, 1, &mut po) };
    assert_eq!(output.u32ValidFrameCount, FRAMES as u32);
    assert!(
        stereo_out.iter().all(|s| (s - 0.125).abs() < 1e-3),
        "-6 dB on both channels: {:?}",
        &stereo_out[..4]
    );
    assert_eq!(mono_in[0], 0.25, "the input is left alone");
    unsafe { config_iface.UnlockForProcess() }.unwrap();

    // SAFETY: drop the descriptors' and init's references.
    drop(ManuallyDrop::into_inner(din2.pFormat));
    drop(ManuallyDrop::into_inner(dout2.pFormat));
    drop(ManuallyDrop::into_inner(din.pFormat));
    drop(ManuallyDrop::into_inner(dout.pFormat));
    drop(ManuallyDrop::into_inner(init.pAPOEndpointProperties));
    assert!(
        std::fs::read_to_string(dir.join("openwave-fx.log"))
            .unwrap()
            .contains("effects running"),
        "the filter logs next to its config"
    );
}

#[test]
fn passes_audio_through_for_an_unconfigured_mic() {
    let apo = create();
    // No endpoint (an engine that passes nothing): nothing to run.
    unsafe { apo.Initialize(&[]) }.unwrap();
    let float = MediaType::create(FLOAT, 32, CHANNELS);
    let mut block = Block {
        buffer: vec![0.0; FRAMES * CHANNELS],
    };
    let d = APO_CONNECTION_DESCRIPTOR {
        Type: APO_CONNECTION_BUFFER_TYPE_EXTERNAL,
        pBuffer: block.buffer.as_ptr() as usize,
        u32MaxFrameCount: FRAMES as u32,
        pFormat: ManuallyDrop::new(Some(float.clone())),
        u32Signature: 0,
    };
    let p: *const APO_CONNECTION_DESCRIPTOR = &d;
    let config_iface: IAudioProcessingObjectConfiguration = apo.cast().unwrap();
    unsafe { config_iface.LockForProcess(&[p], &[p]) }.unwrap();
    let rt: IAudioProcessingObjectRT = apo.cast().unwrap();
    assert_eq!(block.run(&rt, 0.25, BUFFER_VALID).0, 0.25);
    unsafe { config_iface.UnlockForProcess() }.unwrap();
    drop(ManuallyDrop::into_inner(d.pFormat));
}

/// An outer object like the audio engine's: it owns the filter's
/// non-delegating IUnknown and passes other interfaces' queries to it.
#[repr(C)]
struct Outer {
    vtbl: &'static IUnknown_Vtbl,
    refs: AtomicU32,
    inner: AtomicPtr<c_void>,
}

unsafe extern "system" fn outer_query(
    this: *mut c_void,
    iid: *const GUID,
    out: *mut *mut c_void,
) -> HRESULT {
    if unsafe { *iid } == IUnknown::IID {
        unsafe { outer_add_ref(this) };
        unsafe { *out = this };
        return HRESULT(0);
    }
    let inner = unsafe { &*this.cast::<Outer>() }
        .inner
        .load(Ordering::SeqCst);
    let vtbl = unsafe { &**inner.cast::<*const IUnknown_Vtbl>() };
    unsafe { (vtbl.QueryInterface)(inner, iid, out) }
}

unsafe extern "system" fn outer_add_ref(this: *mut c_void) -> u32 {
    unsafe { &*this.cast::<Outer>() }
        .refs
        .fetch_add(1, Ordering::SeqCst)
        + 1
}

unsafe extern "system" fn outer_release(this: *mut c_void) -> u32 {
    unsafe { &*this.cast::<Outer>() }
        .refs
        .fetch_sub(1, Ordering::SeqCst)
        - 1
}

static OUTER_VTBL: IUnknown_Vtbl = IUnknown_Vtbl {
    QueryInterface: outer_query,
    AddRef: outer_add_ref,
    Release: outer_release,
};

#[test]
fn lets_the_audio_engine_aggregate_it() {
    test_dir();
    let outer: &'static Outer = Box::leak(Box::new(Outer {
        vtbl: &OUTER_VTBL,
        refs: AtomicU32::new(1),
        inner: AtomicPtr::new(std::ptr::null_mut()),
    }));
    let refs = || outer.refs.load(Ordering::SeqCst);
    let outer_ptr = outer as *const Outer as *mut c_void;
    let outer_unknown = unsafe { IUnknown::from_raw_borrowed(&outer_ptr) }.unwrap();
    let factory = factory();

    // Aggregated, only the non-delegating IUnknown may be asked for.
    let refused = unsafe { factory.CreateInstance::<_, IAudioProcessingObject>(outer_unknown) };
    assert_eq!(
        refused.unwrap_err().code(),
        windows::Win32::Foundation::CLASS_E_NOAGGREGATION
    );
    let inner: IUnknown = unsafe { factory.CreateInstance(outer_unknown) }.unwrap();
    outer.inner.store(inner.as_raw(), Ordering::SeqCst);
    assert_eq!(
        refs(),
        1,
        "the filter holds no reference to its outer object"
    );

    // Interfaces count on the outer object, and ask it for others.
    let apo: IAudioProcessingObject = inner.cast().unwrap();
    assert_eq!(refs(), 2);
    unsafe { apo.Initialize(&[]) }.unwrap();
    let reg = unsafe { apo.GetRegistrationProperties() }.unwrap();
    assert_eq!(unsafe { (*reg).clsid }, CLSID);
    unsafe { CoTaskMemFree(Some(reg as *const c_void)) };
    let rt: IAudioProcessingObjectRT = apo.cast().unwrap();
    assert_eq!(refs(), 3);
    assert_eq!(unsafe { rt.CalcInputFrames(FRAMES as u32) }, FRAMES as u32);
    let config: IAudioProcessingObjectConfiguration = rt.cast().unwrap();
    let _effects: IAudioSystemEffects2 = config.cast().unwrap();
    let identity: IUnknown = apo.cast().unwrap();
    assert_eq!(
        identity.as_raw(),
        outer_ptr,
        "IUnknown is the outer object's"
    );
    drop((identity, _effects, config, rt, apo));
    assert_eq!(refs(), 1);
    drop(inner);
}
