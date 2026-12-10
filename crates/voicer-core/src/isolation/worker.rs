//! The `voicer-ai` thread: owns the isolation runtime and runs one job at a time.
//!
//! audio.cpp handles are not thread-safe and report errors per thread, so everything touching
//! them happens here. Backpressure: the job queue holds one job (`sync_channel(1)`; the UI
//! disables "Isolar voz" while a job runs), progress and cancel are atomics, and the event
//! channel holds 4 events. The loaded model is dropped after [`IDLE_UNLOAD`] without jobs.

use std::ops::Range;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TrySendError};
use std::time::{Duration, Instant};

use super::audiocpp::{AudioCppIsolator, Backend};
use super::ffi::Api;
use super::{ChunkPlan, IsoError, VoiceIsolator, isolate_region};
use crate::audio::AudioBuffer;

pub const IDLE_UNLOAD: Duration = Duration::from_secs(5 * 60);
const EVENT_QUEUE: usize = 4;

#[derive(Clone, Debug, PartialEq)]
pub struct EngineConfig {
    pub lib_dir: PathBuf,
    pub model: PathBuf,
    pub backend: Backend,
}

#[derive(Debug)]
pub struct Job {
    pub id: u64,
    pub input: AudioBuffer,
    pub range: Range<usize>,
    pub engine: EngineConfig,
}

#[derive(Debug)]
pub enum Event {
    /// Loading the runtime/model (first job, or after an idle unload).
    Loading {
        id: u64,
    },
    Started {
        id: u64,
        backend: String,
    },
    Done {
        id: u64,
        voice: AudioBuffer,
        seconds: f64,
        backend: String,
    },
    Cancelled {
        id: u64,
    },
    Failed {
        id: u64,
        message: String,
    },
}

/// Builds an isolator inside the worker thread.
pub type Factory = Box<dyn FnMut(&EngineConfig) -> Result<Box<dyn VoiceIsolator>, IsoError> + Send>;

pub struct Worker {
    jobs: SyncSender<Job>,
    pub events: Receiver<Event>,
    pub progress: Arc<AtomicU32>,
    pub cancel: Arc<AtomicBool>,
    pub busy: Arc<AtomicBool>,
}

impl Worker {
    /// Worker backed by audio.cpp.
    pub fn spawn_audiocpp() -> Worker {
        let mut api: Option<(PathBuf, Arc<Api>)> = None;
        Worker::spawn(Box::new(move |cfg: &EngineConfig| {
            let a = match &api {
                Some((dir, a)) if *dir == cfg.lib_dir => a.clone(),
                _ => {
                    let a = Arc::new(Api::load(&cfg.lib_dir).map_err(|e| IsoError::Runtime(e.to_string()))?);
                    super::audiocpp::install_logger(&a);
                    api = Some((cfg.lib_dir.clone(), a.clone()));
                    a
                }
            };
            Ok(Box::new(AudioCppIsolator::new(a, &cfg.model, cfg.backend, 0)?) as Box<dyn VoiceIsolator>)
        }))
    }

    pub fn spawn(mut factory: Factory) -> Worker {
        let (jobs, job_rx) = mpsc::sync_channel::<Job>(1);
        let (ev_tx, events) = mpsc::sync_channel::<Event>(EVENT_QUEUE);
        let progress = Arc::new(AtomicU32::new(0));
        let cancel = Arc::new(AtomicBool::new(false));
        let busy = Arc::new(AtomicBool::new(false));
        let (p, c, b) = (progress.clone(), cancel.clone(), busy.clone());
        std::thread::Builder::new()
            .name("voicer-ai".into())
            .spawn(move || {
                let mut loaded: Option<(EngineConfig, Box<dyn VoiceIsolator>)> = None;
                let mut last_used = Instant::now();
                loop {
                    let job = match job_rx.recv_timeout(Duration::from_secs(5)) {
                        Ok(j) => j,
                        Err(RecvTimeoutError::Timeout) => {
                            if loaded.is_some() && last_used.elapsed() > IDLE_UNLOAD {
                                log::info!("isolation model idle, unloading");
                                loaded = None;
                            }
                            continue;
                        }
                        Err(RecvTimeoutError::Disconnected) => break,
                    };
                    let id = job.id;
                    let result = run_job(&mut factory, &mut loaded, job, &p, &c, &ev_tx);
                    last_used = Instant::now();
                    let ev = match result {
                        Ok((voice, seconds, backend)) => Event::Done { id, voice, seconds, backend },
                        Err(IsoError::Cancelled) => Event::Cancelled { id },
                        Err(e) => {
                            // A failed runtime may be in a bad state: rebuild it next time.
                            loaded = None;
                            Event::Failed { id, message: e.to_string() }
                        }
                    };
                    b.store(false, Ordering::Release);
                    // Terminal events block: the UI always drains, so this cannot deadlock.
                    if ev_tx.send(ev).is_err() {
                        break;
                    }
                }
            })
            .expect("spawn voicer-ai thread");
        Worker { jobs, events, progress, cancel, busy }
    }

    /// Queue a job. Fails when one is already running (the UI prevents this).
    pub fn submit(&self, job: Job) -> Result<(), Job> {
        if self.busy.swap(true, Ordering::AcqRel) {
            return Err(job);
        }
        self.cancel.store(false, Ordering::Relaxed);
        self.progress.store(0, Ordering::Relaxed);
        self.jobs.try_send(job).map_err(|e| {
            self.busy.store(false, Ordering::Release);
            match e {
                TrySendError::Full(j) | TrySendError::Disconnected(j) => j,
            }
        })
    }

    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    pub fn is_busy(&self) -> bool {
        self.busy.load(Ordering::Acquire)
    }
}

fn run_job(
    factory: &mut Factory,
    loaded: &mut Option<(EngineConfig, Box<dyn VoiceIsolator>)>,
    job: Job,
    progress: &AtomicU32,
    cancel: &AtomicBool,
    ev: &SyncSender<Event>,
) -> Result<(AudioBuffer, f64, String), IsoError> {
    if loaded.as_ref().map(|(c, _)| c != &job.engine).unwrap_or(true) {
        *loaded = None; // free the old model before loading another
        let _ = ev.try_send(Event::Loading { id: job.id });
        let iso = factory(&job.engine)?;
        *loaded = Some((job.engine.clone(), iso));
    }
    if cancel.load(Ordering::Relaxed) {
        return Err(IsoError::Cancelled);
    }
    let iso = &mut loaded.as_mut().unwrap().1;
    let backend = iso.backend_name();
    let _ = ev.try_send(Event::Started { id: job.id, backend: backend.clone() });
    let t = Instant::now();
    let voice = isolate_region(iso.as_mut(), &job.input, job.range, &ChunkPlan::default(), cancel, progress)?;
    Ok((AudioBuffer::new(voice), t.elapsed().as_secs_f64(), backend))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Half;
    impl VoiceIsolator for Half {
        fn process(&mut self, x: &[f32]) -> Result<Vec<f32>, IsoError> {
            std::thread::sleep(Duration::from_millis(5));
            Ok(x.iter().map(|v| v * 0.5).collect())
        }
        fn backend_name(&self) -> String {
            "mock".into()
        }
    }

    fn cfg() -> EngineConfig {
        EngineConfig { lib_dir: "/x".into(), model: "/m".into(), backend: Backend::Cpu }
    }

    fn wait_terminal(w: &Worker) -> Event {
        loop {
            match w.events.recv_timeout(Duration::from_secs(20)).expect("event") {
                Event::Loading { .. } | Event::Started { .. } => continue,
                e => return e,
            }
        }
    }

    #[test]
    fn runs_job_and_reports_done() {
        let w = Worker::spawn(Box::new(|_| Ok(Box::new(Half) as Box<dyn VoiceIsolator>)));
        let input = AudioBuffer::new(vec![1.0; 48_000 * 3]);
        w.submit(Job { id: 7, input, range: 1000..2000, engine: cfg() }).unwrap();
        assert!(w.is_busy());
        match wait_terminal(&w) {
            Event::Done { id, voice, .. } => {
                assert_eq!(id, 7);
                assert_eq!(voice.len(), 1000);
                assert!(voice.iter().all(|v| (*v - 0.5).abs() < 1e-6));
            }
            e => panic!("{e:?}"),
        }
        assert!(!w.is_busy());
    }

    #[test]
    fn second_submit_while_busy_is_refused() {
        let w = Worker::spawn(Box::new(|_| Ok(Box::new(Half) as Box<dyn VoiceIsolator>)));
        let input = AudioBuffer::new(vec![0.1; 48_000 * 40]);
        w.submit(Job { id: 1, input: input.clone(), range: 0..input.len(), engine: cfg() }).unwrap();
        assert!(w.submit(Job { id: 2, input, range: 0..10, engine: cfg() }).is_err());
        w.cancel();
        assert!(matches!(wait_terminal(&w), Event::Cancelled { id: 1 }));
    }

    #[test]
    fn factory_failure_is_reported() {
        let w = Worker::spawn(Box::new(|_| Err(IsoError::Runtime("sem GPU".into()))));
        w.submit(Job { id: 3, input: AudioBuffer::new(vec![0.0; 100]), range: 0..100, engine: cfg() }).unwrap();
        match wait_terminal(&w) {
            Event::Failed { id: 3, message } => assert!(message.contains("sem GPU")),
            e => panic!("{e:?}"),
        }
    }
}
