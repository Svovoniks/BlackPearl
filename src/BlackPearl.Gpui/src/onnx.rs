//! The CPU subset of ONNX Runtime 1.31.1's C API shared by voice and camera search.
//! Run synchronously with known tensor shapes and caller-owned storage.
use libloading::{Library, library_filename};
use std::{
    ffi::{CStr, c_char, c_void},
    mem::size_of_val,
    ptr::{NonNull, null, null_mut},
    sync::OnceLock,
};

type Ptr = *mut c_void;
type Status = Ptr;
type Release = unsafe extern "system" fn(Ptr);
type Setting = unsafe extern "system" fn(Ptr, i32) -> Status;

#[repr(C)]
struct ApiBase {
    get_api: unsafe extern "system" fn(u32) -> *const Api,
}

// Prefix of struct OrtApi in onnxruntime_c_api.h, API version 31. Unused
// entries occupy one function pointer each. Slot numbers are zero-based,
// measured with offsetof(OrtApi, field) / sizeof(void*) on x86_64.
#[repr(C)]
struct Api {
    _status: [usize; 3],
    create_env: unsafe extern "system" fn(i32, *const c_char, *mut Ptr) -> Status, // 3
    _env: [usize; 4],
    create_session_from_array:
        unsafe extern "system" fn(Ptr, *const c_void, usize, Ptr, *mut Ptr) -> Status, // 8
    run: unsafe extern "system" fn(
        Ptr,
        *const c_void,
        *const *const c_char,
        *const Ptr,
        usize,
        *const *const c_char,
        usize,
        *mut Ptr,
    ) -> Status,
    create_options: unsafe extern "system" fn(*mut Ptr) -> Status,
    _options: [usize; 2],
    execution: Setting, // 13
    _other: [usize; 9],
    optimize: Setting, // 23
    intra: Setting,
    inter: Setting,
    _session: [usize; 23],
    tensor: unsafe extern "system" fn(Ptr, Ptr, usize, *const i64, usize, i32, *mut Ptr) -> Status, // 49
    _tensors: [usize; 19],
    create_memory: unsafe extern "system" fn(i32, i32, *mut Ptr) -> Status, // 69
    _memory: [usize; 22],
    release_env: Release, // 92
    release_status: Release,
    release_memory: Release,
    release_session: Release,
    release_value: Release,
    _types: [usize; 3],
    release_options: Release, // 100
}

struct Handle(NonNull<c_void>, Release);
impl Handle {
    fn raw(&self) -> Ptr {
        self.0.as_ptr()
    }
}
impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: Each successful creation owns exactly one handle. The
        // function pointer is its matching destructor in the resident DLL.
        unsafe { (self.1)(self.raw()) };
    }
}

impl Api {
    fn load() -> Option<&'static Self> {
        // Keep the DLL loaded while the process is running. Settings tests
        // and room sessions can own different CPU sessions concurrently.
        static LIBRARY: OnceLock<Option<Library>> = OnceLock::new();
        let lib = LIBRARY
            .get_or_init(|| {
                let exe = std::env::current_exe().ok()?;
                let path = exe.parent()?.join(library_filename("onnxruntime"));
                if !path.is_absolute() || !path.is_file() {
                    return None;
                }
                // SAFETY: Use only the packaged library by absolute path.
                unsafe { Library::new(path).ok() }
            })
            .as_ref()?;
        // SAFETY: OrtGetApiBase and GetApi return library-owned tables.
        // An older runtime fails the version check with a null pointer.
        unsafe {
            let base = lib
                .get::<unsafe extern "system" fn() -> *const ApiBase>(b"OrtGetApiBase")
                .ok()?()
            .as_ref()?;
            (base.get_api)(31).as_ref()
        }
    }
    fn check(&self, status: Status) -> Option<()> {
        if status.is_null() {
            return Some(());
        }
        // SAFETY: Every failure returns one owned OrtStatus.
        unsafe { (self.release_status)(status) };
        None
    }
    fn create(&self, release: Release, make: impl FnOnce(*mut Ptr) -> Status) -> Option<Handle> {
        let mut raw = null_mut();
        self.check(make(&mut raw))?;
        Some(Handle(NonNull::new(raw)?, release))
    }
}

pub(crate) struct Session {
    api: &'static Api,
    session: Handle,
    memory: Handle,
    _environment: Handle,
}

// SAFETY: CPU sessions can move between threads. Each synchronous run
// borrows the session exclusively.
unsafe impl Send for Session {}

impl Session {
    pub fn available() -> bool {
        Api::load().is_some()
    }

    pub fn open(model: &[u8]) -> Option<Self> {
        let api = Api::load()?;
        // SAFETY: The model bytes are valid for session creation and the
        // options remain alive until it finishes. Use the sequential CPU
        // executor with full graph optimization as in SpeechDetector.
        unsafe {
            let env = api.create(api.release_env, |out| {
                (api.create_env)(3, c"BlackPearl".as_ptr(), out)
            })?;
            let options = api.create(api.release_options, |out| (api.create_options)(out))?;
            api.check((api.execution)(options.raw(), 0))?;
            api.check((api.optimize)(options.raw(), 99))?;
            api.check((api.intra)(options.raw(), 1))?;
            api.check((api.inter)(options.raw(), 1))?;
            let session = api.create(api.release_session, |out| {
                (api.create_session_from_array)(
                    env.raw(),
                    model.as_ptr().cast(),
                    model.len(),
                    options.raw(),
                    out,
                )
            })?;
            let memory = api.create(api.release_memory, |out| (api.create_memory)(1, 0, out))?;
            Some(Self {
                api,
                session,
                memory,
                _environment: env,
            })
        }
    }
    // Fixed arrays also keep the speech detector's audio path allocation-free
    // on the Rust side. OrtValue handles must die before the borrowed slices.
    pub fn run<const I: usize, const O: usize>(
        &mut self,
        mut inputs: [Tensor<'_>; I],
        mut outputs: [Tensor<'_>; O],
    ) -> Option<()> {
        let inputs = self.bind(&mut inputs)?;
        let mut outputs = self.bind(&mut outputs)?;
        // SAFETY: Both arrays have exactly the advertised lengths. Each
        // handle borrows a distinct mutable slice until this run returns.
        unsafe {
            self.api.check((self.api.run)(
                self.session.raw(),
                null(),
                inputs.names.as_ptr(),
                inputs.values.as_ptr(),
                I,
                outputs.names.as_ptr(),
                O,
                outputs.values.as_mut_ptr(),
            ))
        }
    }

    fn bind<'a, const N: usize>(
        &self,
        tensors: &'a mut [Tensor<'_>; N],
    ) -> Option<Bindings<'a, N>> {
        let mut bound = Bindings {
            names: [null(); N],
            values: [null_mut(); N],
            handles: std::array::from_fn(|_| None),
            borrow: std::marker::PhantomData,
        };
        for (i, tensor) in tensors.iter_mut().enumerate() {
            let (name, shape, data, bytes, kind) = match tensor {
                Tensor::Floats(n, v, s) => (n, s, v.as_mut_ptr().cast(), size_of_val(*v), 1),
                Tensor::Integers(n, v, s) => (n, s, v.as_mut_ptr().cast(), size_of_val(*v), 7),
            };
            // SAFETY: ORT checks the byte count against the shape, copies
            // dimensions and borrows the typed buffer retained by Bindings.
            let handle = self.api.create(self.api.release_value, |out| unsafe {
                (self.api.tensor)(
                    self.memory.raw(),
                    data,
                    bytes,
                    shape.as_ptr(),
                    shape.len(),
                    kind,
                    out,
                )
            })?;
            bound.names[i] = name.as_ptr();
            bound.values[i] = handle.raw();
            bound.handles[i] = Some(handle);
        }
        Some(bound)
    }
}

pub(crate) enum Tensor<'a> {
    Floats(&'static CStr, &'a mut [f32], &'a [i64]),
    Integers(&'static CStr, &'a mut [i64], &'a [i64]),
}

struct Bindings<'a, const N: usize> {
    names: [*const c_char; N],
    values: [Ptr; N],
    handles: [Option<Handle>; N],
    borrow: std::marker::PhantomData<&'a mut ()>,
}
