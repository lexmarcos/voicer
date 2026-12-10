//! The take library: WAV files (32-bit float, 48 kHz mono) plus an `index.json`.
//!
//! Layout under the data dir (`$VOICER_HOME`, else `~/.local/share/voicer`):
//!   takes/<id>.wav   index.json   settings.json   runtime/   models/
//! The index is written to a temp file and renamed, so a crash never corrupts it.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::audio::io::{self, IoError, WavFormat};
use crate::audio::{AudioBuffer, SAMPLE_RATE};
use crate::peaks::PeakPyramid;

pub type TakeId = u64;

pub const THUMB_COLS: usize = 96;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Take {
    pub id: TakeId,
    pub name: String,
    pub created_unix: i64,
    pub len_samples: u64,
    /// Sidebar mini-waveform: (min, max) per column, scaled to ±127.
    #[serde(default)]
    pub thumb: Vec<(i8, i8)>,
}

impl Take {
    pub fn seconds(&self) -> f64 {
        self.len_samples as f64 / SAMPLE_RATE as f64
    }
}

pub fn data_dir() -> PathBuf {
    if let Some(p) = std::env::var_os("VOICER_HOME") {
        return PathBuf::from(p);
    }
    dirs::data_dir().unwrap_or_else(|| PathBuf::from(".")).join("voicer")
}

pub fn now_unix() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

#[derive(Default, Serialize, Deserialize)]
struct Index {
    takes: Vec<Take>,
}

pub struct Library {
    dir: PathBuf,
    pub takes: Vec<Take>, // newest first
}

impl Library {
    pub fn open(dir: &Path) -> std::io::Result<Library> {
        fs::create_dir_all(dir.join("takes"))?;
        let index: Index =
            fs::read(dir.join("index.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        // Drop entries whose audio file vanished.
        let takes =
            index.takes.into_iter().filter(|t| dir.join("takes").join(format!("{}.wav", t.id)).exists()).collect();
        Ok(Library { dir: dir.to_path_buf(), takes })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn wav_path(&self, id: TakeId) -> PathBuf {
        self.dir.join("takes").join(format!("{id}.wav"))
    }

    pub fn get(&self, id: TakeId) -> Option<&Take> {
        self.takes.iter().find(|t| t.id == id)
    }

    fn new_id(&self) -> TakeId {
        let base = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0);
        let max = self.takes.iter().map(|t| t.id).max().unwrap_or(0);
        base.max(max + 1)
    }

    /// Next default name, e.g. "Gravação 3".
    pub fn next_name(&self, prefix: &str) -> String {
        let n = self
            .takes
            .iter()
            .filter_map(|t| t.name.strip_prefix(prefix).and_then(|s| s.trim().parse::<u32>().ok()))
            .max()
            .unwrap_or(0);
        format!("{prefix} {}", n + 1)
    }

    /// Store new audio as a take and return its metadata.
    pub fn add(&mut self, name: String, audio: &AudioBuffer) -> Result<Take, IoError> {
        let id = self.new_id();
        io::export_wav(&self.wav_path(id), audio, WavFormat::Float32)?;
        let take = Take { id, name, created_unix: now_unix(), len_samples: audio.len() as u64, thumb: thumb(audio) };
        self.takes.insert(0, take.clone());
        self.save_index()?;
        Ok(take)
    }

    /// Overwrite a take's audio after an edit.
    pub fn save_audio(&mut self, id: TakeId, audio: &AudioBuffer, peaks: Option<&PeakPyramid>) -> Result<(), IoError> {
        io::export_wav(&self.wav_path(id), audio, WavFormat::Float32)?;
        if let Some(t) = self.takes.iter_mut().find(|t| t.id == id) {
            t.len_samples = audio.len() as u64;
            t.thumb = match peaks {
                Some(p) if p.len() == audio.len() => p.thumbnail(audio, THUMB_COLS),
                _ => thumb(audio),
            };
        }
        self.save_index()?;
        Ok(())
    }

    /// Update a take's metadata after its WAV was rewritten elsewhere (e.g. a background save).
    pub fn update_take(&mut self, id: TakeId, len_samples: u64, thumb: Vec<(i8, i8)>) -> std::io::Result<()> {
        if let Some(t) = self.takes.iter_mut().find(|t| t.id == id) {
            t.len_samples = len_samples;
            t.thumb = thumb;
        }
        self.save_index()
    }

    pub fn load_audio(&self, id: TakeId) -> Result<AudioBuffer, IoError> {
        let x = io::import(&self.wav_path(id), crate::limits::MAX_TAKE_SAMPLES)?;
        Ok(AudioBuffer::new(x.samples))
    }

    pub fn rename(&mut self, id: TakeId, name: String) -> std::io::Result<()> {
        if let Some(t) = self.takes.iter_mut().find(|t| t.id == id) {
            t.name = name;
        }
        self.save_index()
    }

    pub fn remove(&mut self, id: TakeId) -> std::io::Result<()> {
        self.takes.retain(|t| t.id != id);
        let _ = fs::remove_file(self.wav_path(id));
        self.save_index()
    }

    pub fn save_index(&self) -> std::io::Result<()> {
        let tmp = self.dir.join("index.json.tmp");
        let data = serde_json::to_vec_pretty(&Index { takes: self.takes.clone() }).map_err(std::io::Error::other)?;
        fs::write(&tmp, data)?;
        fs::rename(tmp, self.dir.join("index.json"))
    }
}

pub fn thumb(audio: &[f32]) -> Vec<(i8, i8)> {
    if audio.is_empty() {
        return vec![(0, 0); THUMB_COLS];
    }
    (0..THUMB_COLS)
        .map(|i| {
            let s = i * audio.len() / THUMB_COLS;
            let e = ((i + 1) * audio.len() / THUMB_COLS).max(s + 1).min(audio.len());
            let c = crate::peaks::raw_column(&audio[s..e]);
            ((c.min * 127.0).round() as i8, (c.max * 127.0).round() as i8)
        })
        .collect()
}

/// "agora", "há 3 min", "há 2 h", "ontem", "há 5 dias", or a date.
pub fn relative_time(then_unix: i64, now_unix: i64) -> String {
    let d = (now_unix - then_unix).max(0);
    match d {
        0..60 => "agora".into(),
        60..3600 => format!("há {} min", d / 60),
        3600..86_400 => format!("há {} h", d / 3600),
        86_400..172_800 => "ontem".into(),
        _ if d < 30 * 86_400 => format!("há {} dias", d / 86_400),
        _ => {
            // Civil date from days since epoch (Howard Hinnant's algorithm).
            let z = then_unix.div_euclid(86_400) + 719_468;
            let era = z.div_euclid(146_097);
            let doe = z - era * 146_097;
            let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
            let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
            let mp = (5 * doy + 2) / 153;
            let day = doy - (153 * mp + 2) / 5 + 1;
            let month = if mp < 10 { mp + 3 } else { mp - 9 };
            let year = yoe + era * 400 + if month <= 2 { 1 } else { 0 };
            format!("{day:02}/{month:02}/{year}")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn add_reload_rename_remove() {
        let d = std::env::temp_dir().join(format!("voicer-lib-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        let mut lib = Library::open(&d).unwrap();
        assert_eq!(lib.next_name("Gravação"), "Gravação 1");
        let a = AudioBuffer::new(vec![0.25; 4800]);
        let t = lib.add("Gravação 1".into(), &a).unwrap();
        assert_eq!(lib.next_name("Gravação"), "Gravação 2");
        let t2 = lib.add("Outra".into(), &a).unwrap();
        assert_ne!(t.id, t2.id);
        lib.rename(t.id, "Entrevista".into()).unwrap();

        let lib2 = Library::open(&d).unwrap();
        assert_eq!(lib2.takes.len(), 2);
        assert_eq!(lib2.get(t.id).unwrap().name, "Entrevista");
        assert_eq!(lib2.load_audio(t.id).unwrap().to_vec(), a.to_vec());

        let mut lib3 = lib2;
        lib3.remove(t2.id).unwrap();
        assert_eq!(Library::open(&d).unwrap().takes.len(), 1);
        fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn relative_times() {
        let now = 1_765_000_000;
        assert_eq!(relative_time(now - 5, now), "agora");
        assert_eq!(relative_time(now - 180, now), "há 3 min");
        assert_eq!(relative_time(now - 7200, now), "há 2 h");
        assert_eq!(relative_time(now - 90_000, now), "ontem");
        assert_eq!(relative_time(now - 5 * 86_400, now), "há 5 dias");
        assert_eq!(relative_time(0, now), "01/01/1970");
    }
}
