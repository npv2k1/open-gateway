use super::{Stats, StoredTrace};
use crate::oauth::crypto::OAuthCipher;
use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{atomic::Ordering::Relaxed, Arc, Mutex},
};
use uuid::Uuid;

const BODY_EXTENSION: &str = "ogbody";

pub(super) struct Spool {
    directory: PathBuf,
    max_bytes: usize,
    cipher: OAuthCipher,
    aad: Vec<u8>,
    stats: Arc<Stats>,
    files: Mutex<BTreeMap<PathBuf, usize>>,
    _lock: File,
}

fn private_file(path: &Path, create_new: bool) -> std::io::Result<File> {
    let mut options = OpenOptions::new();
    options
        .write(true)
        .create(!create_new)
        .create_new(create_new);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)
}

impl Spool {
    pub(super) fn open(
        directory: PathBuf,
        max_bytes: usize,
        cipher_key: [u8; 32],
        aad: Vec<u8>,
        stats: Arc<Stats>,
    ) -> anyhow::Result<Self> {
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
            builder.mode(0o700);
            builder.create(&directory)?;
            anyhow::ensure!(
                fs::symlink_metadata(&directory)?.permissions().mode() & 0o077 == 0
                    && !fs::symlink_metadata(&directory)?.file_type().is_symlink(),
                "Log spool requires a private directory"
            );
        }
        #[cfg(not(unix))]
        builder.create(&directory)?;

        let lock = private_file(&directory.join(".lock"), false)?;
        lock.try_lock()
            .map_err(|_| anyhow::anyhow!("Log spool is in use"))?;
        let mut files = BTreeMap::new();
        for entry in fs::read_dir(&directory)? {
            let entry = entry?;
            let path = entry.path();
            if !entry.file_type()?.is_file()
                || !path
                    .file_stem()
                    .and_then(|part| part.to_str())
                    .is_some_and(|part| Uuid::parse_str(part).is_ok())
            {
                continue;
            }
            match path.extension().and_then(|ext| ext.to_str()) {
                Some(BODY_EXTENSION) => {
                    files.insert(path, entry.metadata()?.len() as usize);
                }
                // These files were interrupted before the atomic rename.
                Some("ogpending") => fs::remove_file(path)?,
                _ => {}
            }
        }
        stats.spooled_rows.store(files.len(), Relaxed);
        Ok(Self {
            directory,
            max_bytes,
            cipher: OAuthCipher::from_key_bytes(cipher_key)?,
            aad,
            stats,
            files: Mutex::new(files),
            _lock: lock,
        })
    }

    pub(super) fn append(&self, row: &StoredTrace) -> anyhow::Result<()> {
        let path = self
            .directory
            .join(format!("{}.{}", row.trace_id, BODY_EXTENSION));
        let mut files = self.files.lock().unwrap();
        if files.contains_key(&path) {
            return Ok(());
        }
        let encrypted = self.cipher.encrypt(&serde_json::to_vec(row)?, &self.aad)?;
        let used: usize = files.values().copied().sum();
        anyhow::ensure!(
            encrypted.len() <= self.max_bytes.saturating_sub(used),
            "Log spool quota reached"
        );

        let pending = path.with_extension("ogpending");
        let write = (|| -> std::io::Result<()> {
            let mut file = private_file(&pending, true)?;
            file.write_all(&encrypted)?;
            file.sync_all()?;
            fs::rename(&pending, &path)?;
            Ok(())
        })();
        if write.is_err() {
            let _ = fs::remove_file(pending);
        }
        write?;
        files.insert(path, encrypted.len());
        self.stats.spooled_rows.store(files.len(), Relaxed);
        sync_directory(&self.directory)?;
        Ok(())
    }

    pub(super) fn batch(
        &self,
        max_bytes: usize,
        gateways: &[String],
    ) -> Vec<(PathBuf, StoredTrace)> {
        let mut files = self.files.lock().unwrap();
        let mut expired = Vec::new();
        let mut batch = Vec::new();
        let mut used = 0;
        for (path, &size) in files.iter() {
            // Read at most one maximum-sized trace even if the queue was resized since capture.
            if size > super::MAX_STORED_BYTES {
                continue;
            }
            if !batch.is_empty() && (batch.len() == 16 || size > max_bytes.saturating_sub(used)) {
                break;
            }
            let Some(row) = self.read(path, size) else {
                // Keep ciphertext if the key or destination was changed.
                continue;
            };
            if row.expired() {
                expired.push(path.clone());
            } else if gateways.contains(&row.gateway) {
                batch.push((path.clone(), row));
                used += size;
            }
        }
        for path in expired {
            if fs::remove_file(&path).is_ok() {
                files.remove(&path);
            }
        }
        self.stats.spooled_rows.store(files.len(), Relaxed);
        batch
    }

    fn read(&self, path: &Path, size: usize) -> Option<StoredTrace> {
        let mut bytes = Vec::with_capacity(size);
        File::open(path)
            .ok()?
            .take(size as u64)
            .read_to_end(&mut bytes)
            .ok()?;
        let decrypted = self.cipher.decrypt(&bytes, &self.aad).ok()?;
        serde_json::from_slice(&decrypted).ok()
    }

    pub(super) fn acknowledge(&self, path: PathBuf) -> std::io::Result<()> {
        let mut files = self.files.lock().unwrap();
        fs::remove_file(&path)?;
        files.remove(&path);
        self.stats.spooled_rows.store(files.len(), Relaxed);
        sync_directory(&self.directory)
    }
}

fn sync_directory(directory: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    File::open(directory)?.sync_all()?;
    #[cfg(not(unix))]
    let _ = directory;
    Ok(())
}
