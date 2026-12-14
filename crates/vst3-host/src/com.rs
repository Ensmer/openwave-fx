//! The objects a host hands to plugins: itself, messages between a plugin's
//! halves, state streams, parameter changes and the editor's callbacks.

#![allow(non_snake_case)]

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ffi::{CString, c_char, c_void};
use std::rc::Rc;

use vst3::Steinberg::Vst::*;
use vst3::Steinberg::*;
use vst3::{Class, ComPtr, ComWrapper, Interface};

use crate::module::c_text;

/// The host, as plugins see it at `initialize`.
struct Host;

impl Class for Host {
    type Interfaces = (IHostApplication,);
}

impl IHostApplicationTrait for Host {
    unsafe fn getName(&self, name: *mut String128) -> tresult {
        if name.is_null() {
            return kInvalidArgument;
        }
        let name = unsafe { &mut *name };
        name.fill(0);
        for (to, from) in name.iter_mut().zip("openwave-fx".encode_utf16()) {
            *to = from as TChar;
        }
        kResultOk
    }

    unsafe fn createInstance(
        &self,
        cid: *mut TUID,
        _iid: *mut TUID,
        obj: *mut *mut c_void,
    ) -> tresult {
        if cid.is_null() || obj.is_null() {
            return kInvalidArgument;
        }
        let wanted: [u8; 16] = unsafe { *cid }.map(|b| b as u8);
        let object = if wanted == IMessage::IID {
            ComWrapper::new(Message::default())
                .to_com_ptr::<IMessage>()
                .map(|p| p.into_raw().cast::<c_void>())
        } else if wanted == IAttributeList::IID {
            ComWrapper::new(Attributes::default())
                .to_com_ptr::<IAttributeList>()
                .map(|p| p.into_raw().cast::<c_void>())
        } else {
            None
        };
        unsafe { *obj = object.unwrap_or(std::ptr::null_mut()) };
        if object.is_some() {
            kResultOk
        } else {
            kNoInterface
        }
    }
}

pub(crate) fn host() -> ComPtr<FUnknown> {
    ComWrapper::new(Host)
        .to_com_ptr::<FUnknown>()
        .expect("the host is an FUnknown")
}

enum Attribute {
    Int(i64),
    Float(f64),
    Text(Vec<TChar>),
    Binary(Vec<u8>),
}

#[derive(Default)]
struct Attributes(RefCell<HashMap<String, Attribute>>);

impl Class for Attributes {
    type Interfaces = (IAttributeList,);
}

impl Attributes {
    unsafe fn put(&self, id: *const c_char, value: Attribute) -> tresult {
        self.0.borrow_mut().insert(unsafe { c_text(id) }, value);
        kResultOk
    }
}

impl IAttributeListTrait for Attributes {
    unsafe fn setInt(&self, id: *const c_char, value: i64) -> tresult {
        unsafe { self.put(id, Attribute::Int(value)) }
    }

    unsafe fn getInt(&self, id: *const c_char, value: *mut i64) -> tresult {
        match self.0.borrow().get(&unsafe { c_text(id) }) {
            Some(Attribute::Int(v)) => {
                unsafe { *value = *v };
                kResultOk
            }
            _ => kResultFalse,
        }
    }

    unsafe fn setFloat(&self, id: *const c_char, value: f64) -> tresult {
        unsafe { self.put(id, Attribute::Float(value)) }
    }

    unsafe fn getFloat(&self, id: *const c_char, value: *mut f64) -> tresult {
        match self.0.borrow().get(&unsafe { c_text(id) }) {
            Some(Attribute::Float(v)) => {
                unsafe { *value = *v };
                kResultOk
            }
            _ => kResultFalse,
        }
    }

    unsafe fn setString(&self, id: *const c_char, string: *const TChar) -> tresult {
        if string.is_null() {
            return kInvalidArgument;
        }
        let mut text = Vec::new();
        let mut i = 0;
        loop {
            let c = unsafe { *string.add(i) };
            text.push(c);
            if c == 0 {
                break;
            }
            i += 1;
        }
        unsafe { self.put(id, Attribute::Text(text)) }
    }

    unsafe fn getString(&self, id: *const c_char, string: *mut TChar, bytes: u32) -> tresult {
        let room = bytes as usize / size_of::<TChar>();
        match self.0.borrow().get(&unsafe { c_text(id) }) {
            Some(Attribute::Text(text)) if room > 0 => {
                let n = text.len().min(room);
                unsafe {
                    std::ptr::copy_nonoverlapping(text.as_ptr(), string, n);
                    *string.add(n - 1) = 0;
                }
                kResultOk
            }
            _ => kResultFalse,
        }
    }

    unsafe fn setBinary(&self, id: *const c_char, data: *const c_void, bytes: u32) -> tresult {
        if data.is_null() {
            return kInvalidArgument;
        }
        let data = unsafe { std::slice::from_raw_parts(data.cast::<u8>(), bytes as usize) };
        unsafe { self.put(id, Attribute::Binary(data.to_vec())) }
    }

    unsafe fn getBinary(
        &self,
        id: *const c_char,
        data: *mut *const c_void,
        bytes: *mut u32,
    ) -> tresult {
        match self.0.borrow().get(&unsafe { c_text(id) }) {
            // The plugin reads it while the attribute list lives.
            Some(Attribute::Binary(b)) => {
                unsafe {
                    *data = b.as_ptr().cast();
                    *bytes = b.len() as u32;
                }
                kResultOk
            }
            _ => kResultFalse,
        }
    }
}

struct Message {
    id: RefCell<CString>,
    attributes: ComPtr<IAttributeList>,
}

impl Default for Message {
    fn default() -> Self {
        Message {
            id: RefCell::default(),
            attributes: ComWrapper::new(Attributes::default())
                .to_com_ptr::<IAttributeList>()
                .expect("an attribute list"),
        }
    }
}

impl Class for Message {
    type Interfaces = (IMessage,);
}

impl IMessageTrait for Message {
    unsafe fn getMessageID(&self) -> FIDString {
        self.id.borrow().as_ptr()
    }

    unsafe fn setMessageID(&self, id: FIDString) {
        *self.id.borrow_mut() = CString::new(unsafe { c_text(id) }).unwrap_or_default();
    }

    unsafe fn getAttributes(&self) -> *mut IAttributeList {
        self.attributes.as_ptr()
    }
}

/// A plugin's state, read and written through `IBStream`.
#[derive(Default)]
pub(crate) struct Stream {
    pub data: RefCell<Vec<u8>>,
    at: Cell<usize>,
}

impl Class for Stream {
    type Interfaces = (IBStream,);
}

impl Stream {
    pub fn with(data: Vec<u8>) -> ComWrapper<Stream> {
        ComWrapper::new(Stream {
            data: RefCell::new(data),
            at: Cell::new(0),
        })
    }
}

/// Past this a plugin's state is refused rather than grown.
const STATE_LIMIT: usize = 16 << 20;

impl IBStreamTrait for Stream {
    unsafe fn read(&self, buffer: *mut c_void, bytes: i32, read: *mut i32) -> tresult {
        if buffer.is_null() || bytes < 0 {
            return kInvalidArgument;
        }
        let data = self.data.borrow();
        let at = self.at.get().min(data.len());
        let n = (bytes as usize).min(data.len() - at);
        unsafe { std::ptr::copy_nonoverlapping(data[at..].as_ptr(), buffer.cast::<u8>(), n) };
        self.at.set(at + n);
        if !read.is_null() {
            unsafe { *read = n as i32 };
        }
        kResultOk
    }

    unsafe fn write(&self, buffer: *mut c_void, bytes: i32, written: *mut i32) -> tresult {
        if buffer.is_null() || bytes < 0 {
            return kInvalidArgument;
        }
        let at = self.at.get();
        let end = at.saturating_add(bytes as usize);
        if end > STATE_LIMIT {
            return kResultFalse;
        }
        let mut data = self.data.borrow_mut();
        if data.len() < end {
            data.resize(end, 0);
        }
        let from = unsafe { std::slice::from_raw_parts(buffer.cast::<u8>(), bytes as usize) };
        data[at..end].copy_from_slice(from);
        self.at.set(end);
        if !written.is_null() {
            unsafe { *written = bytes };
        }
        kResultOk
    }

    unsafe fn seek(&self, pos: i64, mode: i32, result: *mut i64) -> tresult {
        let from = match mode {
            0 => 0,
            1 => self.at.get() as i64,
            2 => self.data.borrow().len() as i64,
            _ => return kInvalidArgument,
        };
        let to = from.saturating_add(pos);
        if to < 0 || to as u64 > STATE_LIMIT as u64 {
            return kInvalidArgument;
        }
        self.at.set(to as usize);
        if !result.is_null() {
            unsafe { *result = to };
        }
        kResultOk
    }

    unsafe fn tell(&self, pos: *mut i64) -> tresult {
        if pos.is_null() {
            return kInvalidArgument;
        }
        unsafe { *pos = self.at.get() as i64 };
        kResultOk
    }
}

/// One parameter's new value for a block.
pub(crate) struct Queue {
    id: u32,
    value: Cell<f64>,
}

impl Class for Queue {
    type Interfaces = (IParamValueQueue,);
}

impl IParamValueQueueTrait for Queue {
    unsafe fn getParameterId(&self) -> ParamID {
        self.id
    }

    unsafe fn getPointCount(&self) -> i32 {
        1
    }

    unsafe fn getPoint(&self, index: i32, offset: *mut i32, value: *mut f64) -> tresult {
        if index != 0 {
            return kInvalidArgument;
        }
        unsafe {
            *offset = 0;
            *value = self.value.get();
        }
        kResultOk
    }

    unsafe fn addPoint(&self, _offset: i32, value: f64, index: *mut i32) -> tresult {
        self.value.set(value);
        if !index.is_null() {
            unsafe { *index = 0 };
        }
        kResultOk
    }
}

/// The parameter changes going into a block, or, for what the plugin reports
/// back, a place for it to write that is not read. Nothing here allocates
/// once made.
pub(crate) struct Changes {
    queues: Vec<ComWrapper<Queue>>,
    /// Where the plugin writes its own changes.
    sink: Option<ComWrapper<Queue>>,
}

impl Class for Changes {
    type Interfaces = (IParameterChanges,);
}

impl Changes {
    pub fn input(values: &[(u32, f64)]) -> ComWrapper<Changes> {
        ComWrapper::new(Changes {
            queues: values
                .iter()
                .map(|&(id, value)| {
                    ComWrapper::new(Queue {
                        id,
                        value: Cell::new(value),
                    })
                })
                .collect(),
            sink: None,
        })
    }

    pub fn output() -> ComWrapper<Changes> {
        ComWrapper::new(Changes {
            queues: Vec::new(),
            sink: Some(ComWrapper::new(Queue {
                id: 0,
                value: Cell::new(0.0),
            })),
        })
    }
}

fn queue_ptr(queue: &ComWrapper<Queue>) -> *mut IParamValueQueue {
    queue
        .as_com_ref::<IParamValueQueue>()
        .map_or(std::ptr::null_mut(), |q| q.as_ptr())
}

impl IParameterChangesTrait for Changes {
    unsafe fn getParameterCount(&self) -> i32 {
        self.queues.len() as i32
    }

    unsafe fn getParameterData(&self, index: i32) -> *mut IParamValueQueue {
        usize::try_from(index)
            .ok()
            .and_then(|i| self.queues.get(i))
            .map_or(std::ptr::null_mut(), queue_ptr)
    }

    unsafe fn addParameterData(
        &self,
        _id: *const ParamID,
        index: *mut i32,
    ) -> *mut IParamValueQueue {
        if !index.is_null() {
            unsafe { *index = 0 };
        }
        self.sink.as_ref().map_or(std::ptr::null_mut(), queue_ptr)
    }
}

/// What the user changed in the editor and the processor hasn't had yet.
pub(crate) type Edits = Rc<RefCell<Vec<(u32, f64)>>>;

/// The editor's way back to the host.
pub(crate) struct Handler(pub Edits);

impl Class for Handler {
    type Interfaces = (IComponentHandler,);
}

impl IComponentHandlerTrait for Handler {
    unsafe fn beginEdit(&self, _id: ParamID) -> tresult {
        kResultOk
    }

    unsafe fn performEdit(&self, id: ParamID, value: f64) -> tresult {
        let mut edits = self.0.borrow_mut();
        match edits.iter_mut().find(|(i, _)| *i == id) {
            Some(e) => e.1 = value,
            None => edits.push((id, value)),
        }
        kResultOk
    }

    unsafe fn endEdit(&self, _id: ParamID) -> tresult {
        kResultOk
    }

    unsafe fn restartComponent(&self, _flags: i32) -> tresult {
        kResultOk
    }
}
