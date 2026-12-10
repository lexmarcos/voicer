//! Safe wrapper over [`super::ffi`]: one loaded voice-isolator session.
//!
//! audio.cpp reports errors per thread (`audiocpp_last_error`) and its handles are not
//! thread-safe, so [`AudioCppIsolator`] is `!Send`: create it, use it and drop it on one thread
//! (the `voicer-ai` worker).

use std::ffi::{CStr, CString, c_char, c_int};
use std::marker::PhantomData;
use std::path::Path;
use std::ptr;
use std::sync::Arc;

use super::ffi::{self, Api};
use super::{IsoError, VoiceIsolator};
use crate::audio::SAMPLE_RATE;

/// Which compute backend to ask for. `Best` lets ggml pick (GPU when available, else CPU).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum Backend {
    #[default]
    Best,
    Gpu,
    Cpu,
}

impl Backend {
    fn name(self) -> &'static CStr {
        match self {
            Backend::Best => c"best",
            Backend::Gpu => c"vulkan",
            Backend::Cpu => c"cpu",
        }
    }
}

pub struct AudioCppIsolator {
    api: Arc<Api>,
    registry: *mut ffi::Registry,
    model: *mut ffi::Model,
    session: *mut ffi::Session,
    backend_desc: String,
    _not_send: PhantomData<*mut ()>,
}

fn cstr(p: *const c_char) -> String {
    if p.is_null() {
        String::new()
    } else {
        // SAFETY: audio.cpp returns NUL-terminated strings that stay valid while the handle lives.
        unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
    }
}

impl AudioCppIsolator {
    /// Load `model_path` (a voice_isolator GGUF) on `backend`. `threads <= 0` means all cores.
    pub fn new(api: Arc<Api>, model_path: &Path, backend: Backend, threads: i32) -> Result<Self, IsoError> {
        let mut me = AudioCppIsolator {
            api,
            registry: ptr::null_mut(),
            model: ptr::null_mut(),
            session: ptr::null_mut(),
            backend_desc: String::new(),
            _not_send: PhantomData,
        };
        let a = me.api.clone();
        let path = CString::new(model_path.as_os_str().as_encoded_bytes())
            .map_err(|_| IsoError::Runtime("caminho do modelo inválido".into()))?;

        // SAFETY: every pointer passed is either null (documented as allowed) or valid for the
        // call; out-pointers are owned by `me` and freed in Drop.
        unsafe {
            check(&a, (a.registry_create)(ptr::null(), &mut me.registry))?;
            let cfg = ffi::ModelConfig {
                family_hint: c"voice_isolator".as_ptr(),
                config_id: ptr::null(),
                weight_id: ptr::null(),
                model_spec_override: ptr::null(),
            };
            check(&a, (a.model_load)(me.registry, path.as_ptr(), &cfg, ptr::null(), &mut me.model))?;
            // audio.cpp rejects threads <= 0: default to the machine's parallelism.
            let threads = if threads > 0 {
                threads
            } else {
                std::thread::available_parallelism().map(|n| n.get() as i32).unwrap_or(4)
            };
            let bc = ffi::BackendConfig { backend: backend.name().as_ptr(), device: 0, threads: threads as c_int };
            check(
                &a,
                (a.session_create)(me.model, c"s2s".as_ptr(), c"offline".as_ptr(), &bc, ptr::null(), &mut me.session),
            )?;

            let (mut b, mut dev, mut name, mut desc) = (ptr::null(), 0, ptr::null(), ptr::null());
            if (a.session_backend)(me.session, &mut b, &mut dev, &mut name, &mut desc) == ffi::OK {
                let (b, name) = (cstr(b), cstr(name));
                me.backend_desc = if name.is_empty() { b } else { format!("{b} · {name}") };
            }
        }
        Ok(me)
    }

    fn check(&self, status: ffi::Status) -> Result<(), IsoError> {
        check(&self.api, status)
    }
}

impl VoiceIsolator for AudioCppIsolator {
    fn process(&mut self, input: &[f32]) -> Result<Vec<f32>, IsoError> {
        let a = self.api.clone();
        // SAFETY: request/result are created and freed here; `input` outlives the run call;
        // result samples are borrowed and copied before `result_free`.
        unsafe {
            let req = (a.request_create)();
            if req.is_null() {
                return Err(IsoError::OutOfMemory("request".into()));
            }
            struct Req<'a>(&'a Api, *mut ffi::Request);
            impl Drop for Req<'_> {
                fn drop(&mut self) {
                    unsafe { (self.0.request_free)(self.1) }
                }
            }
            let req = Req(&a, req);
            self.check((a.request_set_audio)(req.1, input.as_ptr(), input.len(), SAMPLE_RATE as c_int, 1))?;

            let mut res = ptr::null_mut();
            self.check((a.session_run)(self.session, req.1, &mut res))?;
            struct Res<'a>(&'a Api, *mut ffi::AcResult);
            impl Drop for Res<'_> {
                fn drop(&mut self) {
                    unsafe { (self.0.result_free)(self.1) }
                }
            }
            let res = Res(&a, res);

            // Prefer the stem named "voice"; fall back to the primary audio output.
            let (mut samples, mut frames, mut rate, mut ch): (*const f32, usize, c_int, c_int) = (ptr::null(), 0, 0, 0);
            let n = (a.result_named_audio_count)(res.1);
            let mut found = false;
            for i in 0..n {
                let mut id = ptr::null();
                let (mut s, mut f, mut r, mut c) = (ptr::null(), 0, 0, 0);
                if (a.result_named_audio)(res.1, i, &mut id, &mut s, &mut f, &mut r, &mut c) == ffi::OK
                    && cstr(id) == "voice"
                {
                    (samples, frames, rate, ch) = (s, f, r, c);
                    found = true;
                    break;
                }
            }
            if !found {
                self.check((a.result_audio)(res.1, &mut samples, &mut frames, &mut rate, &mut ch))?;
            }
            if samples.is_null() || ch < 1 {
                return Err(IsoError::Runtime("o modelo não devolveu áudio".into()));
            }
            if rate as u32 != SAMPLE_RATE {
                return Err(IsoError::Runtime(format!("taxa inesperada na saída: {rate} Hz")));
            }
            let ch = ch as usize;
            let data = std::slice::from_raw_parts(samples, frames * ch);
            let out: Vec<f32> = if ch == 1 {
                data.to_vec()
            } else {
                data.chunks_exact(ch).map(|f| f.iter().sum::<f32>() / ch as f32).collect()
            };
            // The contract is "same length as the input". Anything else is a runtime bug we must
            // surface, not paper over.
            if out.len() != input.len() {
                return Err(IsoError::Runtime(format!(
                    "o modelo devolveu {} amostras para {}",
                    out.len(),
                    input.len()
                )));
            }
            Ok(out)
        }
    }

    fn backend_name(&self) -> String {
        self.backend_desc.clone()
    }
}

impl Drop for AudioCppIsolator {
    fn drop(&mut self) {
        // SAFETY: freeing NULL is a documented no-op; handles keep their parents alive.
        unsafe {
            (self.api.session_free)(self.session);
            (self.api.model_free)(self.model);
            (self.api.registry_free)(self.registry);
        }
    }
}

fn check(api: &Api, status: ffi::Status) -> Result<(), IsoError> {
    if status == ffi::OK {
        return Ok(());
    }
    // SAFETY: both return borrowed static/thread-local strings.
    let (msg, what) = unsafe { (cstr((api.last_error)()), cstr((api.status_string)(status))) };
    Err(match status {
        5 => IsoError::OutOfMemory(msg),
        _ => IsoError::Runtime(if msg.is_empty() { what } else { format!("{what}: {msg}") }),
    })
}

/// Library build string, e.g. for the About/Settings screen.
pub fn build_version(api: &Api) -> String {
    // SAFETY: returns a static string.
    cstr(unsafe { (api.build_version)() })
}

/// Silence audio.cpp's stderr chatter and route it into `log` instead.
pub fn install_logger(api: &Api) {
    unsafe extern "C" fn cb(level: c_int, text: *const c_char, _: *mut std::ffi::c_void) {
        let _ = std::panic::catch_unwind(|| {
            let t = cstr(text);
            let t = t.trim_end();
            if t.is_empty() {
                return;
            }
            match level {
                4 => log::error!(target: "audiocpp", "{t}"),
                3 => log::warn!(target: "audiocpp", "{t}"),
                2 => log::info!(target: "audiocpp", "{t}"),
                _ => log::debug!(target: "audiocpp", "{t}"),
            }
        });
    }
    // SAFETY: the callback is a plain function that never unwinds across the boundary.
    unsafe { (api.log_set)(Some(cb), ptr::null_mut()) }
}
