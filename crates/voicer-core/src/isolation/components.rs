//! The two downloadable AI components, pinned by URL, size and sha256.
//!
//! Hashes were recorded from the files downloaded on 2026-12-09 (audio.cpp release v0.9.8 and
//! Hugging Face `Etherll/voice-isolator-GGUF` at revision 76a44d32).
//!
//! The runtimes are the `-portable` builds: ggml picks a CPU kernel set at run time (sse42 …
//! haswell … zen4). The plain builds assume AVX-512 and die with SIGILL on e.g. a Ryzen 5000.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub struct Component {
    pub id: &'static str,
    pub label: &'static str,
    pub url: &'static str,
    pub sha256: &'static str,
    pub size: u64,
}

pub const RUNTIME_VERSION: &str = "v0.9.8";

pub const RUNTIME_VULKAN: Component = Component {
    id: "runtime-vulkan",
    label: "Motor de IA (GPU · Vulkan)",
    url: "https://github.com/0xShug0/audio.cpp/releases/download/v0.9.8/audio-v0.9.8-lib-ubuntu-x64-vulkan-portable.tar.gz",
    sha256: "73db8f1f6071a73868871fca8985d2c6711d10de69a2fd09df52c244d9f8759d",
    size: 47_098_925,
};

pub const RUNTIME_CPU: Component = Component {
    id: "runtime-cpu",
    label: "Motor de IA (CPU)",
    url: "https://github.com/0xShug0/audio.cpp/releases/download/v0.9.8/audio-v0.9.8-lib-ubuntu-x64-cpu-portable.tar.gz",
    sha256: "a8980c7a848c6aa30f1f01bc701054379e2e4da297fc65606d38c03feea5bb53",
    size: 33_287_225,
};

pub const MODEL_OFFLINE: Component = Component {
    id: "voice-isolator-offline-f32",
    label: "Modelo Voice Isolator (Inworld)",
    url: "https://huggingface.co/Etherll/voice-isolator-GGUF/resolve/76a44d3262a3f248f02d34142857af0cec9c91ce/voice-isolator-offline-f32.gguf",
    sha256: "2ad7c614f2a1b8258f314167a62e124683c2a28511b0c5b17cda4625fde9ca54",
    size: 256_289_664,
};

/// Which runtime flavour is installed / wanted.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum RuntimeFlavor {
    #[default]
    Vulkan,
    Cpu,
}

impl RuntimeFlavor {
    pub fn component(self) -> &'static Component {
        match self {
            RuntimeFlavor::Vulkan => &RUNTIME_VULKAN,
            RuntimeFlavor::Cpu => &RUNTIME_CPU,
        }
    }
    fn dir_name(self) -> &'static str {
        match self {
            RuntimeFlavor::Vulkan => "vulkan",
            RuntimeFlavor::Cpu => "cpu",
        }
    }
}

/// Where components live under the app data dir.
pub struct Paths {
    pub root: PathBuf,
}

impl Paths {
    pub fn new(data_dir: &Path) -> Self {
        Paths { root: data_dir.to_path_buf() }
    }
    pub fn runtime_dir(&self, f: RuntimeFlavor) -> PathBuf {
        self.root.join("runtime").join(RUNTIME_VERSION).join(f.dir_name())
    }
    pub fn runtime_lib_dir(&self, f: RuntimeFlavor) -> PathBuf {
        self.runtime_dir(f).join("libs")
    }
    pub fn runtime_archive(&self, f: RuntimeFlavor) -> PathBuf {
        self.root.join("downloads").join(format!("{}.tar.gz", f.component().id))
    }
    pub fn model(&self) -> PathBuf {
        self.root.join("models").join("voice-isolator-offline-f32.gguf")
    }

    pub fn runtime_installed(&self, f: RuntimeFlavor) -> bool {
        self.runtime_lib_dir(f).join(super::ffi::LIB_NAME).exists()
    }
    pub fn model_installed(&self) -> bool {
        std::fs::metadata(self.model()).map(|m| m.len() == MODEL_OFFLINE.size).unwrap_or(false)
    }

    /// Download and install whatever is missing. Blocking; run on a worker thread.
    pub fn install(
        &self,
        f: RuntimeFlavor,
        progress: &crate::download::Progress,
    ) -> Result<(), crate::download::DownloadError> {
        use std::sync::atomic::Ordering;
        let mut total = 0;
        if !self.runtime_installed(f) {
            total += f.component().size;
        }
        if !self.model_installed() {
            total += MODEL_OFFLINE.size;
        }
        // Progress is reported over both files together.
        let base = std::sync::atomic::AtomicU64::new(0);
        let step = |c: &Component, dest: &Path| -> Result<(), crate::download::DownloadError> {
            let p = crate::download::Progress::default();
            let watcher_done = &p.done;
            // Forward per-file progress into the combined counter after the call.
            let r = std::thread::scope(|s| {
                let h = s.spawn(|| crate::download::download(c.url, dest, c.sha256, c.size, &p));
                while !h.is_finished() {
                    if progress.cancel.load(Ordering::Relaxed) {
                        p.cancel.store(true, Ordering::Relaxed);
                    }
                    progress
                        .done
                        .store(base.load(Ordering::Relaxed) + watcher_done.load(Ordering::Relaxed), Ordering::Relaxed);
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
                h.join().expect("download thread")
            });
            base.fetch_add(c.size, Ordering::Relaxed);
            r
        };
        progress.total.store(total, Ordering::Relaxed);
        progress.done.store(0, Ordering::Relaxed);
        if !self.runtime_installed(f) {
            let archive = self.runtime_archive(f);
            step(f.component(), &archive)?;
            crate::download::unpack_tar_gz(&archive, &self.runtime_dir(f), &["libs/", "include/", "LICENSE"])?;
            let _ = std::fs::remove_file(&archive);
        }
        if !self.model_installed() {
            step(&MODEL_OFFLINE, &self.model())?;
        }
        progress.done.store(total, Ordering::Relaxed);
        Ok(())
    }
}
