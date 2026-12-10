//! Streaming downloads with sha256 verification, resume and cancel.
//!
//! Memory is constant: one 64 KiB buffer plus the hasher, whatever the file size. Data goes to
//! `<dest>.part`; only a verified file is renamed into place. A cancelled or failed download
//! keeps its `.part` so the next attempt resumes with an HTTP Range request.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use sha2::{Digest, Sha256};

use crate::limits::IO_BUFFER_BYTES;

#[derive(Debug, thiserror::Error)]
pub enum DownloadError {
    #[error("cancelado")]
    Cancelled,
    #[error("sem conexão ou servidor indisponível: {0}")]
    Network(String),
    #[error("o arquivo baixado não passou na verificação")]
    Checksum,
    #[error("espaço em disco insuficiente")]
    DiskFull,
    #[error("erro de arquivo: {0}")]
    Io(io::Error),
    #[error("pacote inválido: {0}")]
    Archive(String),
}

impl From<io::Error> for DownloadError {
    fn from(e: io::Error) -> Self {
        if e.raw_os_error() == Some(28) { DownloadError::DiskFull } else { DownloadError::Io(e) }
    }
}

/// Shared progress/cancel state, read by the UI.
#[derive(Default)]
pub struct Progress {
    pub done: AtomicU64,
    pub total: AtomicU64,
    pub cancel: AtomicBool,
}

/// Copy `src` to `dst` through a fixed buffer, hashing and counting as it goes.
pub fn copy_hashed(
    src: &mut dyn Read,
    dst: &mut dyn Write,
    hasher: &mut Sha256,
    progress: &Progress,
) -> Result<u64, DownloadError> {
    let mut buf = vec![0u8; IO_BUFFER_BYTES];
    let mut n_total = 0u64;
    loop {
        if progress.cancel.load(Ordering::Relaxed) {
            return Err(DownloadError::Cancelled);
        }
        let n = match src.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(DownloadError::Network(e.to_string())),
        };
        dst.write_all(&buf[..n])?;
        hasher.update(&buf[..n]);
        n_total += n as u64;
        progress.done.fetch_add(n as u64, Ordering::Relaxed);
    }
    Ok(n_total)
}

pub fn hex(d: &[u8]) -> String {
    d.iter().map(|b| format!("{b:02x}")).collect()
}

fn part_path(dest: &Path) -> PathBuf {
    let mut s = dest.as_os_str().to_owned();
    s.push(".part");
    PathBuf::from(s)
}

/// Download `url` to `dest`, verifying `sha256`. Resumes an existing `.part`.
pub fn download(url: &str, dest: &Path, sha256: &str, size: u64, progress: &Progress) -> Result<(), DownloadError> {
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }
    let part = part_path(dest);
    progress.total.store(size, Ordering::Relaxed);

    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_connect(Some(Duration::from_secs(15)))
        .timeout_recv_body(Some(Duration::from_secs(30)))
        .build()
        .into();

    let mut last_err = None;
    for (attempt, backoff) in [0u64, 1, 4, 10].into_iter().enumerate() {
        if attempt > 0 {
            std::thread::sleep(Duration::from_secs(backoff));
        }
        match try_once(&agent, url, &part, progress) {
            Ok(()) => {
                last_err = None;
                break;
            }
            Err(DownloadError::Network(e)) => last_err = Some(DownloadError::Network(e)),
            Err(e) => return Err(e),
        }
    }
    if let Some(e) = last_err {
        return Err(e);
    }

    // Verify by re-hashing the finished file (also covers resumed downloads).
    let mut h = Sha256::new();
    let mut f = File::open(&part)?;
    let counter = Progress::default();
    copy_hashed(&mut f, &mut io::sink(), &mut h, &counter)?;
    if hex(&h.finalize()) != sha256 {
        let _ = fs::remove_file(&part);
        return Err(DownloadError::Checksum);
    }
    fs::rename(&part, dest)?;
    Ok(())
}

fn try_once(agent: &ureq::Agent, url: &str, part: &Path, progress: &Progress) -> Result<(), DownloadError> {
    let have = fs::metadata(part).map(|m| m.len()).unwrap_or(0);
    let mut req = agent.get(url);
    if have > 0 {
        req = req.header("Range", &format!("bytes={have}-"));
    }
    let mut resp = req.call().map_err(|e| DownloadError::Network(e.to_string()))?;
    let resumed = resp.status().as_u16() == 206;
    let mut file = OpenOptions::new().create(true).write(true).truncate(false).open(part)?;
    if resumed {
        file.seek(io::SeekFrom::End(0))?;
        progress.done.store(have, Ordering::Relaxed);
    } else {
        file.set_len(0)?;
        progress.done.store(0, Ordering::Relaxed);
    }
    let mut w = io::BufWriter::with_capacity(IO_BUFFER_BYTES, file);
    let mut reader = resp.body_mut().as_reader();
    // Hash is recomputed over the whole file afterwards; this one only drives the copy loop.
    copy_hashed(&mut reader, &mut w, &mut Sha256::new(), progress)?;
    w.flush()?;
    Ok(())
}

/// Unpack a `.tar.gz` into `dest`, keeping only entries whose path starts with one of `keep`.
/// Extraction happens into `<dest>.tmp` and is renamed into place at the end.
pub fn unpack_tar_gz(archive: &Path, dest: &Path, keep: &[&str]) -> Result<(), DownloadError> {
    let tmp = dest.with_extension("tmp");
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(&tmp)?;
    let gz = flate2::read::GzDecoder::new(io::BufReader::with_capacity(IO_BUFFER_BYTES, File::open(archive)?));
    let mut ar = tar::Archive::new(gz);
    for entry in ar.entries().map_err(|e| DownloadError::Archive(e.to_string()))? {
        let mut entry = entry.map_err(|e| DownloadError::Archive(e.to_string()))?;
        let path = entry.path().map_err(|e| DownloadError::Archive(e.to_string()))?.into_owned();
        let rel = path.strip_prefix("./").unwrap_or(&path).to_string_lossy().into_owned();
        if !keep.iter().any(|k| rel.starts_with(k)) {
            continue;
        }
        // unpack_in refuses absolute paths and `..` components.
        entry.unpack_in(&tmp).map_err(|e| DownloadError::Archive(e.to_string()))?;
    }
    let _ = fs::remove_dir_all(dest);
    fs::rename(&tmp, dest)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Endless pseudo-random reader with a size cap.
    struct Gen {
        left: u64,
        s: u32,
    }
    impl Read for Gen {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let n = (buf.len() as u64).min(self.left) as usize;
            for b in &mut buf[..n] {
                self.s = self.s.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                *b = (self.s >> 16) as u8;
            }
            self.left -= n as u64;
            Ok(n)
        }
    }

    #[test]
    fn copy_counts_hashes_and_streams() {
        let size = 50 * 1024 * 1024;
        let p = Progress::default();
        let mut h = Sha256::new();
        let n = copy_hashed(&mut Gen { left: size, s: 1 }, &mut io::sink(), &mut h, &p).unwrap();
        assert_eq!(n, size);
        assert_eq!(p.done.load(Ordering::Relaxed), size);
        // same bytes → same hash
        let mut h2 = Sha256::new();
        copy_hashed(&mut Gen { left: size, s: 1 }, &mut io::sink(), &mut h2, &Progress::default()).unwrap();
        assert_eq!(h.finalize(), h2.finalize());
    }

    #[test]
    fn cancel_stops_copy() {
        let p = Progress::default();
        p.cancel.store(true, Ordering::Relaxed);
        let r = copy_hashed(&mut Gen { left: 1000, s: 1 }, &mut io::sink(), &mut Sha256::new(), &p);
        assert!(matches!(r, Err(DownloadError::Cancelled)));
    }

    #[test]
    fn tar_filter_and_safety() {
        let d = std::env::temp_dir().join(format!("voicer-tar-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        let archive = d.join("a.tar.gz");
        {
            let gz = flate2::write::GzEncoder::new(File::create(&archive).unwrap(), flate2::Compression::fast());
            let mut b = tar::Builder::new(gz);
            for (name, data) in
                [("./libs/libx.so", b"lib".as_slice()), ("./include/x.h", b"h"), ("./junk/big.bin", b"no")]
            {
                let mut hdr = tar::Header::new_gnu();
                hdr.set_size(data.len() as u64);
                hdr.set_mode(0o644);
                hdr.set_cksum();
                b.append_data(&mut hdr, name, data).unwrap();
            }
            b.into_inner().unwrap().finish().unwrap();
        }
        let out = d.join("rt");
        unpack_tar_gz(&archive, &out, &["libs/", "include/"]).unwrap();
        assert!(out.join("libs/libx.so").exists());
        assert!(out.join("include/x.h").exists());
        assert!(!out.join("junk").exists());
        fs::remove_dir_all(&d).ok();
    }
}
