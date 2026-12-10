//! Raw bindings to audio.cpp's C ABI (`include/audiocpp.h`, ABI 0.6, release v0.9.8).
//!
//! The library is opened at run time with `libloading`, so Voicer runs without it and only the
//! voice-isolation feature needs it. Every symbol is resolved up front: a missing one turns into
//! [`LoadError::MissingSymbol`] instead of a crash on first use.
//!
//! Only the subset Voicer calls is declared. Signatures were copied from the header that ships
//! inside `audio-v0.9.8-lib-ubuntu-x64-*.tar.gz`.

use std::ffi::{c_char, c_int, c_void};
use std::marker::{PhantomData, PhantomPinned};
use std::path::Path;

/// ABI version this binding was written against.
pub const ABI_MAJOR: u32 = 0;
pub const ABI_MINOR: u32 = 6;

macro_rules! opaque {
    ($($name:ident),*) => {$(
        #[repr(C)]
        pub struct $name {
            _data: [u8; 0],
            _marker: PhantomData<(*mut u8, PhantomPinned)>,
        }
    )*};
}
opaque!(Registry, Model, Session, Options, Request, AcResult);

pub type Status = c_int;
pub const OK: Status = 0;

#[repr(C)]
pub struct ModelConfig {
    pub family_hint: *const c_char,
    pub config_id: *const c_char,
    pub weight_id: *const c_char,
    pub model_spec_override: *const c_char,
}

#[repr(C)]
pub struct BackendConfig {
    pub backend: *const c_char,
    pub device: c_int,
    pub threads: c_int,
}

pub type LogCallback = Option<unsafe extern "C" fn(level: c_int, text: *const c_char, user: *mut c_void)>;

#[derive(Debug, thiserror::Error)]
pub enum LoadError {
    #[error("não foi possível abrir a biblioteca: {0}")]
    Open(String),
    #[error("biblioteca incompatível: símbolo ausente {0}")]
    MissingSymbol(&'static str),
    #[error("versão de ABI incompatível: {major}.{minor} (esperado {ABI_MAJOR}.{ABI_MINOR})")]
    Abi { major: u32, minor: u32 },
}

pub struct Api {
    pub abi_version: unsafe extern "C" fn() -> u32,
    pub build_version: unsafe extern "C" fn() -> *const c_char,
    pub last_error: unsafe extern "C" fn() -> *const c_char,
    pub status_string: unsafe extern "C" fn(Status) -> *const c_char,
    pub log_set: unsafe extern "C" fn(LogCallback, *mut c_void),

    pub options_create: unsafe extern "C" fn() -> *mut Options,
    pub options_set: unsafe extern "C" fn(*mut Options, *const c_char, *const c_char) -> Status,
    pub options_free: unsafe extern "C" fn(*mut Options),

    pub registry_create: unsafe extern "C" fn(*const c_char, *mut *mut Registry) -> Status,
    pub registry_free: unsafe extern "C" fn(*mut Registry),

    pub model_load: unsafe extern "C" fn(
        *mut Registry,
        *const c_char,
        *const ModelConfig,
        *const Options,
        *mut *mut Model,
    ) -> Status,
    pub model_free: unsafe extern "C" fn(*mut Model),
    pub model_family: unsafe extern "C" fn(*const Model) -> *const c_char,
    pub model_supports: unsafe extern "C" fn(*const Model, *const c_char, *const c_char) -> c_int,

    pub session_create: unsafe extern "C" fn(
        *const Model,
        *const c_char,
        *const c_char,
        *const BackendConfig,
        *const Options,
        *mut *mut Session,
    ) -> Status,
    pub session_free: unsafe extern "C" fn(*mut Session),
    pub session_backend: unsafe extern "C" fn(
        *const Session,
        *mut *const c_char,
        *mut c_int,
        *mut *const c_char,
        *mut *const c_char,
    ) -> Status,
    pub session_run: unsafe extern "C" fn(*mut Session, *const Request, *mut *mut AcResult) -> Status,

    pub request_create: unsafe extern "C" fn() -> *mut Request,
    pub request_free: unsafe extern "C" fn(*mut Request),
    pub request_set_audio: unsafe extern "C" fn(*mut Request, *const f32, usize, c_int, c_int) -> Status,
    pub request_set_option: unsafe extern "C" fn(*mut Request, *const c_char, *const c_char) -> Status,

    pub result_free: unsafe extern "C" fn(*mut AcResult),
    pub result_audio:
        unsafe extern "C" fn(*const AcResult, *mut *const f32, *mut usize, *mut c_int, *mut c_int) -> Status,
    pub result_named_audio_count: unsafe extern "C" fn(*const AcResult) -> usize,
    pub result_named_audio: unsafe extern "C" fn(
        *const AcResult,
        usize,
        *mut *const c_char,
        *mut *const f32,
        *mut usize,
        *mut c_int,
        *mut c_int,
    ) -> Status,

    // Declared last so the function pointers above never outlive the mapping.
    _lib: libloading::Library,
}

impl Api {
    /// Open `libaudiocpp.so` from `lib_dir` and resolve every symbol Voicer uses.
    pub fn load(lib_dir: &Path) -> Result<Self, LoadError> {
        let path = lib_dir.join(LIB_NAME);
        // SAFETY: loading a shared library runs its initializers. The library is the pinned,
        // sha256-verified audio.cpp release that Voicer downloaded itself.
        let lib = unsafe { libloading::Library::new(&path) }.map_err(|e| LoadError::Open(e.to_string()))?;

        macro_rules! sym {
            ($name:literal) => {{
                // SAFETY: the type is the field's type, copied from the header.
                let s =
                    unsafe { lib.get(concat!($name, "\0").as_bytes()) }.map_err(|_| LoadError::MissingSymbol($name))?;
                *s
            }};
        }

        let api = Api {
            abi_version: sym!("audiocpp_abi_version"),
            build_version: sym!("audiocpp_build_version"),
            last_error: sym!("audiocpp_last_error"),
            status_string: sym!("audiocpp_status_string"),
            log_set: sym!("audiocpp_log_set"),
            options_create: sym!("audiocpp_options_create"),
            options_set: sym!("audiocpp_options_set"),
            options_free: sym!("audiocpp_options_free"),
            registry_create: sym!("audiocpp_registry_create"),
            registry_free: sym!("audiocpp_registry_free"),
            model_load: sym!("audiocpp_model_load"),
            model_free: sym!("audiocpp_model_free"),
            model_family: sym!("audiocpp_model_family"),
            model_supports: sym!("audiocpp_model_supports"),
            session_create: sym!("audiocpp_session_create"),
            session_free: sym!("audiocpp_session_free"),
            session_backend: sym!("audiocpp_session_backend"),
            session_run: sym!("audiocpp_session_run"),
            request_create: sym!("audiocpp_request_create"),
            request_free: sym!("audiocpp_request_free"),
            request_set_audio: sym!("audiocpp_request_set_audio"),
            request_set_option: sym!("audiocpp_request_set_option"),
            result_free: sym!("audiocpp_result_free"),
            result_audio: sym!("audiocpp_result_audio"),
            result_named_audio_count: sym!("audiocpp_result_named_audio_count"),
            result_named_audio: sym!("audiocpp_result_named_audio"),
            _lib: lib,
        };

        // SAFETY: no arguments, returns a plain integer.
        let v = unsafe { (api.abi_version)() };
        let (major, minor) = (v >> 16, (v >> 8) & 0xff);
        let allow = std::env::var_os("VOICER_ALLOW_ABI").is_some();
        if !allow && (major != ABI_MAJOR || minor != ABI_MINOR) {
            return Err(LoadError::Abi { major, minor });
        }
        Ok(api)
    }
}

#[cfg(target_os = "linux")]
pub const LIB_NAME: &str = "libaudiocpp.so";
#[cfg(target_os = "macos")]
pub const LIB_NAME: &str = "libaudiocpp.dylib";
#[cfg(target_os = "windows")]
pub const LIB_NAME: &str = "audiocpp.dll";
