//! A plugin's own editor, in a window of its own.
//!
//! The editor talks to the plugin's controller; what the user changes is
//! passed on to its processor, whose state is what the audio filter loads.

#![allow(non_snake_case)]

use std::cell::{Cell, RefCell};
use std::path::Path;
use std::rc::Rc;
use std::time::{Duration, Instant};

use openwave_fx_dsp::{Effect, Vst3Config};
use vst3::Steinberg::Vst::*;
use vst3::Steinberg::*;
use vst3::{Class, ComPtr, ComWrapper};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::UpdateWindow;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Ole::OleInitialize;
use windows::Win32::UI::HiDpi::{
    AdjustWindowRectExForDpi, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForWindow,
    SetThreadDpiAwarenessContext,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CW_USEDEFAULT, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetClientRect,
    GetMessageW, IDC_ARROW, KillTimer, LoadCursorW, MSG, PostQuitMessage, RegisterClassW, SW_SHOW,
    SWP_NOMOVE, SWP_NOZORDER, SetForegroundWindow, SetTimer, SetWindowPos, ShowWindow,
    TranslateMessage, WINDOW_EX_STYLE, WINDOW_STYLE, WM_CLOSE, WM_DESTROY, WM_SIZE, WM_TIMER,
    WNDCLASSW, WS_CAPTION, WS_CLIPCHILDREN, WS_MAXIMIZEBOX, WS_MINIMIZEBOX, WS_OVERLAPPED,
    WS_SYSMENU, WS_THICKFRAME,
};
use windows::core::{HSTRING, w};

use crate::com::{Edits, Handler, Stream, host};
use crate::module;
use crate::plugin::{Plugin, State};

/// How often, at most, a change is reported while the editor is open.
const REPORT: Duration = Duration::from_millis(200);

/// What the window procedure needs.
#[derive(Clone)]
struct Open {
    view: ComPtr<IPlugView>,
    plugin: Rc<RefCell<Plugin>>,
    edits: Edits,
}

thread_local! {
    static OPEN: RefCell<Option<Open>> = const { RefCell::new(None) };
    /// Set while the host resizes the window itself.
    static RESIZING: Cell<bool> = const { Cell::new(false) };
}

/// The window's state, cloned out so no borrow is held while the plugin runs
/// (it may call back in).
fn open() -> Option<Open> {
    OPEN.with(|o| o.borrow().clone())
}

/// Passes what changed to the processor.
fn flush(open: &Open) {
    let edits = std::mem::take(&mut *open.edits.borrow_mut());
    if let Ok(mut plugin) = open.plugin.try_borrow_mut() {
        plugin.apply(&edits);
    }
}

/// Sizes the window so its inside is `width` by `height`.
fn fit(window: HWND, style: WINDOW_STYLE, width: i32, height: i32) {
    let mut rect = RECT {
        left: 0,
        top: 0,
        right: width,
        bottom: height,
    };
    unsafe {
        let dpi = GetDpiForWindow(window);
        let _ = AdjustWindowRectExForDpi(&mut rect, style, false, WINDOW_EX_STYLE::default(), dpi);
        RESIZING.set(true);
        let _ = SetWindowPos(
            window,
            None,
            0,
            0,
            rect.right - rect.left,
            rect.bottom - rect.top,
            SWP_NOMOVE | SWP_NOZORDER,
        );
        RESIZING.set(false);
    }
}

/// The editor asking for another size.
struct Frame {
    window: HWND,
    style: WINDOW_STYLE,
}

impl Class for Frame {
    type Interfaces = (IPlugFrame,);
}

impl IPlugFrameTrait for Frame {
    unsafe fn resizeView(&self, view: *mut IPlugView, size: *mut ViewRect) -> tresult {
        if size.is_null() {
            return kInvalidArgument;
        }
        let new = unsafe { &*size };
        fit(
            self.window,
            self.style,
            new.right - new.left,
            new.bottom - new.top,
        );
        if let Some(view) = unsafe { vst3::ComRef::from_raw(view) } {
            unsafe { view.onSize(size) };
        }
        kResultOk
    }
}

unsafe extern "system" fn procedure(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        WM_SIZE if !RESIZING.get() => {
            if let Some(open) = open() {
                let mut r = RECT::default();
                if unsafe { GetClientRect(window, &mut r) }.is_ok() && r.right > 0 {
                    let mut size = ViewRect {
                        left: 0,
                        top: 0,
                        right: r.right,
                        bottom: r.bottom,
                    };
                    unsafe { open.view.onSize(&mut size) };
                }
            }
            LRESULT(0)
        }
        WM_TIMER => {
            if let Some(open) = open() {
                flush(&open);
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            // The view lets go of the window before the window goes.
            if let Some(open) = open() {
                flush(&open);
                unsafe {
                    open.view.removed();
                    open.view.setFrame(std::ptr::null_mut());
                }
            }
            let _ = unsafe { DestroyWindow(window) };
            LRESULT(0)
        }
        WM_DESTROY => {
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(window, message, wparam, lparam) },
    }
}

fn controller_of(
    module: &module::Module,
    plugin: &Plugin,
    host: &ComPtr<FUnknown>,
) -> Result<(ComPtr<IEditController>, bool), String> {
    // A plugin may be both halves in one object.
    if let Some(c) = plugin.component().cast::<IEditController>() {
        return Ok((c, false));
    }
    let mut cid: TUID = [0; 16];
    if unsafe { plugin.component().getControllerClassId(&mut cid) } != kResultOk {
        return Err("it has no editor".into());
    }
    let controller: ComPtr<IEditController> =
        module.create(&cid).ok_or("cannot create its editor")?;
    if unsafe { controller.initialize(host.as_ptr()) } != kResultOk {
        return Err("its editor did not initialize".into());
    }
    Ok((controller, true))
}

fn read_state(get: impl FnOnce(*mut IBStream) -> tresult) -> Option<Vec<u8>> {
    let stream = ComWrapper::new(Stream::default());
    let ptr = stream.to_com_ptr::<IBStream>()?;
    (get(ptr.as_ptr()) == kResultOk)
        .then(|| stream.data.borrow().clone())
        .filter(|d| !d.is_empty())
}

fn give_state(data: &[u8], set: impl FnOnce(*mut IBStream) -> tresult) {
    let stream = Stream::with(data.to_vec());
    if let Some(ptr) = stream.to_com_ptr::<IBStream>() {
        set(ptr.as_ptr());
    }
}

/// Shows the editor of the plugin `config` names, with its saved state, until
/// the user closes the window; returns the state then. Blocks, and runs this
/// thread's messages: call it from a thread that does nothing else with COM.
pub fn edit(config: &Vst3Config, title: &str) -> Result<State, String> {
    edit_live(config, title, |_| {})
}

/// [`edit`], also calling `changed` with the processor's new state as the
/// user changes things, a few times a second at most: what to save for the
/// change to be heard while the editor is open.
pub fn edit_live(
    config: &Vst3Config,
    title: &str,
    mut changed: impl FnMut(&[u8]),
) -> Result<State, String> {
    // Editors use drag and drop and the clipboard, which want OLE; and they
    // draw at the monitor's own scale.
    unsafe {
        let _ = OleInitialize(None);
        SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    let dll = module::resolve(Path::new(&config.path))?;
    let saved = State::from_config(config)?;
    let module = module::load(&dll)?;
    let module = module.lock().unwrap_or_else(|p| p.into_inner());
    let cid = module.class(&dll, config.class.as_deref())?;
    let mut plugin = Plugin::create(&module, &cid, &saved)?;
    plugin.prepare(48_000.0, 1);

    let host = host();
    let (controller, separate) = controller_of(&module, &plugin, &host)?;
    let edits: Edits = Rc::default();
    let handler = ComWrapper::new(Handler(edits.clone()));
    if let Some(h) = handler.to_com_ptr::<IComponentHandler>() {
        unsafe { controller.setComponentHandler(h.as_ptr()) };
    }
    // The two halves talk to each other.
    let points = separate
        .then(|| {
            Some((
                plugin.component().cast::<IConnectionPoint>()?,
                controller.cast::<IConnectionPoint>()?,
            ))
        })
        .flatten();
    if let Some((a, b)) = &points {
        unsafe {
            a.connect(b.as_ptr());
            b.connect(a.as_ptr());
        }
    }
    if let Some(data) = plugin.component_state() {
        give_state(&data, |s| unsafe { controller.setComponentState(s) });
    }
    if let Some(data) = &saved.controller {
        give_state(data, |s| unsafe { controller.setState(s) });
    }

    let result = (|| {
        let view = unsafe { ComPtr::from_raw(controller.createView(c"editor".as_ptr())) }
            .ok_or("it has no editor")?;
        if unsafe { view.isPlatformTypeSupported(kPlatformTypeHWND) } != kResultTrue {
            return Err("its editor is not a Windows one".to_string());
        }
        let plugin = Rc::new(RefCell::new(plugin));
        run_window(title, view, plugin.clone(), edits.clone(), &mut changed)?;
        let plugin = plugin.borrow();
        Ok(State {
            component: plugin.component_state().filter(|d| !d.is_empty()),
            controller: read_state(|s| unsafe { controller.getState(s) }),
        })
    })();

    if let Some((a, b)) = &points {
        unsafe {
            a.disconnect(b.as_ptr());
            b.disconnect(a.as_ptr());
        }
    }
    unsafe { controller.setComponentHandler(std::ptr::null_mut()) };
    if separate {
        unsafe { controller.terminate() };
    }
    result
}

/// The window with the view in it, until it is closed.
fn run_window(
    title: &str,
    view: ComPtr<IPlugView>,
    plugin: Rc<RefCell<Plugin>>,
    edits: Edits,
    changed: &mut dyn FnMut(&[u8]),
) -> Result<(), String> {
    let fail = |e: windows::core::Error| format!("cannot open a window: {}", e.message());
    let instance = unsafe { GetModuleHandleW(None) }.map_err(fail)?;
    let class = w!("openwave-fx plugin editor");
    // Fails harmlessly if registered before.
    unsafe {
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(procedure),
            hInstance: instance.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).map_err(fail)?,
            lpszClassName: class,
            ..Default::default()
        })
    };
    let mut style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX | WS_CLIPCHILDREN;
    if unsafe { view.canResize() } == kResultTrue {
        style |= WS_THICKFRAME | WS_MAXIMIZEBOX;
    }
    let window = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            class,
            &HSTRING::from(title),
            style,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            None,
            None,
            Some(instance.into()),
            None,
        )
    }
    .map_err(fail)?;

    if let Some(scaled) = view.cast::<IPlugViewContentScaleSupport>() {
        let dpi = unsafe { GetDpiForWindow(window) };
        unsafe { scaled.setContentScaleFactor(dpi as f32 / 96.0) };
    }
    let frame = ComWrapper::new(Frame { window, style });
    if let Some(f) = frame.to_com_ptr::<IPlugFrame>() {
        unsafe { view.setFrame(f.as_ptr()) };
    }
    let mut size = ViewRect {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    if unsafe { view.getSize(&mut size) } == kResultOk && size.right > size.left {
        fit(
            window,
            style,
            size.right - size.left,
            size.bottom - size.top,
        );
    }
    if unsafe { view.attached(window.0, kPlatformTypeHWND) } != kResultOk {
        unsafe {
            view.setFrame(std::ptr::null_mut());
            let _ = DestroyWindow(window);
        }
        return Err("its editor did not open".into());
    }
    // Some editors only know their size once attached.
    if unsafe { view.getSize(&mut size) } == kResultOk && size.right > size.left {
        fit(
            window,
            style,
            size.right - size.left,
            size.bottom - size.top,
        );
    }
    // Compared with the state rather than the edits: loading one of its own
    // presets changes a plugin without an edit per parameter.
    let state = |p: &RefCell<Plugin>| {
        p.try_borrow()
            .ok()
            .and_then(|p| p.component_state())
            .filter(|d| !d.is_empty())
    };
    let mut reported = state(&plugin);
    let mut looked = Instant::now();
    OPEN.with(|o| {
        *o.borrow_mut() = Some(Open {
            view,
            plugin: plugin.clone(),
            edits,
        })
    });
    unsafe {
        let _ = ShowWindow(window, SW_SHOW);
        let _ = UpdateWindow(window);
        let _ = SetForegroundWindow(window);
        SetTimer(Some(window), 1, 30, None);
        let mut message = MSG::default();
        // Ends on WM_QUIT (0) or an error (-1).
        while GetMessageW(&mut message, None, 0, 0).0 > 0 {
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
            if message.message == WM_TIMER && looked.elapsed() >= REPORT {
                looked = Instant::now();
                let now = state(&plugin);
                if now.is_some() && now != reported {
                    reported = now;
                    changed(reported.as_deref().unwrap_or_default());
                }
            }
        }
        let _ = KillTimer(Some(window), 1);
    }
    OPEN.with(|o| o.borrow_mut().take());
    Ok(())
}
