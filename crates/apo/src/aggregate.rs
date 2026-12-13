//! COM aggregation, which Windows' audio engine uses for every filter.
//!
//! The engine creates a filter with an outer object of its own (`pUnkOuter`)
//! and asks for the filter's *non-delegating* `IUnknown`. Every other
//! interface the filter hands out must then send `QueryInterface`, `AddRef`
//! and `Release` to that outer object. windows-rs objects can't be
//! aggregated, so this wraps one: [`Aggregate`] has hand-made vtables whose
//! `IUnknown` methods go to the outer object (or to its own non-delegating
//! `IUnknown` when there is none) and whose other methods call the wrapped
//! [`crate::Apo`].

use std::ffi::c_void;
use std::mem::offset_of;
use std::sync::atomic::{AtomicU32, Ordering};

use windows::Win32::Foundation::{E_NOINTERFACE, E_POINTER, HANDLE, S_OK};
use windows::Win32::Media::Audio::Apo::{
    APO_CONNECTION_DESCRIPTOR, APO_CONNECTION_PROPERTY, APO_REG_PROPERTIES, IAudioProcessingObject,
    IAudioProcessingObject_Vtbl, IAudioProcessingObjectConfiguration,
    IAudioProcessingObjectConfiguration_Vtbl, IAudioProcessingObjectRT,
    IAudioProcessingObjectRT_Vtbl, IAudioSystemEffects, IAudioSystemEffects_Vtbl,
    IAudioSystemEffects2, IAudioSystemEffects2_Vtbl,
};
use windows_core::{GUID, HRESULT, IUnknown, IUnknown_Vtbl, Interface, Result};

/// One filter as COM sees it: a vtable pointer per interface, then state.
#[repr(C)]
pub struct Aggregate {
    /// The non-delegating `IUnknown`: only the outer object holds it.
    unknown: &'static IUnknown_Vtbl,
    apo: &'static IAudioProcessingObject_Vtbl,
    rt: &'static IAudioProcessingObjectRT_Vtbl,
    config: &'static IAudioProcessingObjectConfiguration_Vtbl,
    effects: &'static IAudioSystemEffects2_Vtbl,
    refs: AtomicU32,
    /// Where the interfaces' `IUnknown` calls go. Not counted: the outer
    /// object owns this one.
    outer: *mut c_void,
    inner_apo: IAudioProcessingObject,
    inner_rt: IAudioProcessingObjectRT,
    inner_config: IAudioProcessingObjectConfiguration,
    inner_effects: IAudioSystemEffects2,
}

const UNKNOWN: usize = offset_of!(Aggregate, unknown);
const APO: usize = offset_of!(Aggregate, apo);
const RT: usize = offset_of!(Aggregate, rt);
const CONFIG: usize = offset_of!(Aggregate, config);
const EFFECTS: usize = offset_of!(Aggregate, effects);

/// Wraps `inner` (a [`crate::Apo`]) for `outer`, or stand-alone when `outer`
/// is null. Returns the non-delegating `IUnknown`, with one reference.
pub fn create(outer: *mut c_void, inner: &IUnknown) -> Result<*mut c_void> {
    let agg = Box::into_raw(Box::new(Aggregate {
        unknown: &UNKNOWN_VTBL,
        apo: &APO_VTBL,
        rt: &RT_VTBL,
        config: &CONFIG_VTBL,
        effects: &EFFECTS_VTBL,
        refs: AtomicU32::new(1),
        outer,
        inner_apo: inner.cast()?,
        inner_rt: inner.cast()?,
        inner_config: inner.cast()?,
        inner_effects: inner.cast()?,
    }));
    let unknown = agg.cast::<u8>().wrapping_add(UNKNOWN).cast::<c_void>();
    if outer.is_null() {
        // Stand-alone: the interfaces count on this object itself.
        unsafe { (*agg).outer = unknown };
    }
    Ok(unknown)
}

/// The non-delegating `QueryInterface`, for the class factory.
///
/// # Safety
///
/// `unknown` comes from [`create`]; `iid` and `out` are valid.
pub unsafe fn query(unknown: *mut c_void, iid: *const GUID, out: *mut *mut c_void) -> HRESULT {
    unsafe { nd_query(unknown, iid, out) }
}

/// The non-delegating `Release`, for the class factory.
///
/// # Safety
///
/// `unknown` comes from [`create`] and holds a reference.
pub unsafe fn release(unknown: *mut c_void) -> u32 {
    unsafe { nd_release(unknown) }
}

/// The aggregate behind an interface pointer whose vtable field is at `off`.
unsafe fn this<'a>(ptr: *mut c_void, off: usize) -> &'a Aggregate {
    unsafe { &*ptr.cast::<u8>().sub(off).cast::<Aggregate>() }
}

fn slot(agg: &Aggregate, off: usize) -> *mut c_void {
    (agg as *const Aggregate as *mut u8)
        .wrapping_add(off)
        .cast()
}

unsafe fn unknown_vtbl(ptr: *mut c_void) -> &'static IUnknown_Vtbl {
    unsafe { &**ptr.cast::<*const IUnknown_Vtbl>() }
}

// The non-delegating IUnknown.

unsafe extern "system" fn nd_query(
    ptr: *mut c_void,
    iid: *const GUID,
    out: *mut *mut c_void,
) -> HRESULT {
    if iid.is_null() || out.is_null() {
        return E_POINTER;
    }
    let agg = unsafe { this(ptr, UNKNOWN) };
    let iid = unsafe { *iid };
    let off = if iid == IUnknown::IID {
        UNKNOWN
    } else if iid == IAudioProcessingObject::IID {
        APO
    } else if iid == IAudioProcessingObjectRT::IID {
        RT
    } else if iid == IAudioProcessingObjectConfiguration::IID {
        CONFIG
    } else if iid == IAudioSystemEffects::IID || iid == IAudioSystemEffects2::IID {
        EFFECTS
    } else {
        unsafe { *out = std::ptr::null_mut() };
        return E_NOINTERFACE;
    };
    let p = slot(agg, off);
    // Counted through the interface handed out: on the outer object for
    // all but the non-delegating IUnknown.
    unsafe { (unknown_vtbl(p).AddRef)(p) };
    unsafe { *out = p };
    S_OK
}

unsafe extern "system" fn nd_add_ref(ptr: *mut c_void) -> u32 {
    unsafe { this(ptr, UNKNOWN) }
        .refs
        .fetch_add(1, Ordering::Relaxed)
        + 1
}

unsafe extern "system" fn nd_release(ptr: *mut c_void) -> u32 {
    let agg = unsafe { this(ptr, UNKNOWN) };
    let left = agg.refs.fetch_sub(1, Ordering::Release) - 1;
    if left == 0 {
        std::sync::atomic::fence(Ordering::Acquire);
        drop(unsafe { Box::from_raw(agg as *const Aggregate as *mut Aggregate) });
    }
    left
}

static UNKNOWN_VTBL: IUnknown_Vtbl = IUnknown_Vtbl {
    QueryInterface: nd_query,
    AddRef: nd_add_ref,
    Release: nd_release,
};

// The delegating IUnknown of every other interface.

unsafe extern "system" fn d_query<const OFF: usize>(
    ptr: *mut c_void,
    iid: *const GUID,
    out: *mut *mut c_void,
) -> HRESULT {
    let outer = unsafe { this(ptr, OFF) }.outer;
    unsafe { (unknown_vtbl(outer).QueryInterface)(outer, iid, out) }
}

unsafe extern "system" fn d_add_ref<const OFF: usize>(ptr: *mut c_void) -> u32 {
    let outer = unsafe { this(ptr, OFF) }.outer;
    unsafe { (unknown_vtbl(outer).AddRef)(outer) }
}

unsafe extern "system" fn d_release<const OFF: usize>(ptr: *mut c_void) -> u32 {
    let outer = unsafe { this(ptr, OFF) }.outer;
    unsafe { (unknown_vtbl(outer).Release)(outer) }
}

const fn delegating<const OFF: usize>() -> IUnknown_Vtbl {
    IUnknown_Vtbl {
        QueryInterface: d_query::<OFF>,
        AddRef: d_add_ref::<OFF>,
        Release: d_release::<OFF>,
    }
}

/// A method that calls the same method of the wrapped interface.
macro_rules! forward {
    ($name:ident, $off:ident, $field:ident, $method:ident ( $($arg:ident: $ty:ty),* $(,)? ) $(-> $ret:ty)?) => {
        unsafe extern "system" fn $name(ptr: *mut c_void $(, $arg: $ty)*) $(-> $ret)? {
            let inner = &unsafe { this(ptr, $off) }.$field;
            unsafe { (inner.vtable().$method)(inner.as_raw() $(, $arg)*) }
        }
    };
}

forward!(reset, APO, inner_apo, Reset() -> HRESULT);
forward!(
    latency,
    APO,
    inner_apo,
    GetLatency(out: *mut i64) -> HRESULT
);
forward!(
    registration,
    APO,
    inner_apo,
    GetRegistrationProperties(out: *mut *mut APO_REG_PROPERTIES) -> HRESULT
);
forward!(
    initialize,
    APO,
    inner_apo,
    Initialize(size: u32, data: *const u8) -> HRESULT
);
forward!(
    input_format,
    APO,
    inner_apo,
    IsInputFormatSupported(
        opposite: *mut c_void,
        requested: *mut c_void,
        out: *mut *mut c_void,
    ) -> HRESULT
);
forward!(
    output_format,
    APO,
    inner_apo,
    IsOutputFormatSupported(
        opposite: *mut c_void,
        requested: *mut c_void,
        out: *mut *mut c_void,
    ) -> HRESULT
);
forward!(
    input_channels,
    APO,
    inner_apo,
    GetInputChannelCount(out: *mut u32) -> HRESULT
);

forward!(
    process,
    RT,
    inner_rt,
    APOProcess(
        inputs: u32,
        input: *const *const APO_CONNECTION_PROPERTY,
        outputs: u32,
        output: *mut *mut APO_CONNECTION_PROPERTY,
    )
);
forward!(
    input_frames,
    RT,
    inner_rt,
    CalcInputFrames(frames: u32) -> u32
);
forward!(
    output_frames,
    RT,
    inner_rt,
    CalcOutputFrames(frames: u32) -> u32
);

forward!(
    lock,
    CONFIG,
    inner_config,
    LockForProcess(
        inputs: u32,
        input: *const *const APO_CONNECTION_DESCRIPTOR,
        outputs: u32,
        output: *const *const APO_CONNECTION_DESCRIPTOR,
    ) -> HRESULT
);
forward!(unlock, CONFIG, inner_config, UnlockForProcess() -> HRESULT);

forward!(
    effects_list,
    EFFECTS,
    inner_effects,
    GetEffectsList(list: *mut *mut GUID, count: *mut u32, event: HANDLE) -> HRESULT
);

static APO_VTBL: IAudioProcessingObject_Vtbl = IAudioProcessingObject_Vtbl {
    base__: delegating::<APO>(),
    Reset: reset,
    GetLatency: latency,
    GetRegistrationProperties: registration,
    Initialize: initialize,
    IsInputFormatSupported: input_format,
    IsOutputFormatSupported: output_format,
    GetInputChannelCount: input_channels,
};

static RT_VTBL: IAudioProcessingObjectRT_Vtbl = IAudioProcessingObjectRT_Vtbl {
    base__: delegating::<RT>(),
    APOProcess: process,
    CalcInputFrames: input_frames,
    CalcOutputFrames: output_frames,
};

static CONFIG_VTBL: IAudioProcessingObjectConfiguration_Vtbl =
    IAudioProcessingObjectConfiguration_Vtbl {
        base__: delegating::<CONFIG>(),
        LockForProcess: lock,
        UnlockForProcess: unlock,
    };

static EFFECTS_VTBL: IAudioSystemEffects2_Vtbl = IAudioSystemEffects2_Vtbl {
    base__: IAudioSystemEffects_Vtbl {
        base__: delegating::<EFFECTS>(),
    },
    GetEffectsList: effects_list,
};
