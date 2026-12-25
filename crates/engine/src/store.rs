//! Jars shared by every project of this computer, named by their hash.

use std::{
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
};

use anyhow::{Context as _, Result, bail};
use sha1::Sha1;
use sha2::{Digest, Sha512};

use crate::{pack::File, paths};

pub struct Store {
    root: PathBuf,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hashes {
    pub size: u64,
    pub sha1: String,
    pub sha512: String,
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Reads everything, copying it to `output`.
fn hash(mut input: impl Read, mut output: impl Write) -> Result<Hashes> {
    let (mut sha1, mut sha512, mut size) = (Sha1::new(), Sha512::new(), 0);
    let mut buffer = vec![0; 128 * 1024];
    loop {
        let length = input.read(&mut buffer)?;
        if length == 0 {
            break;
        }
        sha1.update(&buffer[..length]);
        sha512.update(&buffer[..length]);
        output.write_all(&buffer[..length])?;
        size += length as u64;
    }
    Ok(Hashes {
        size,
        sha1: hex(&sha1.finalize()),
        sha512: hex(&sha512.finalize()),
    })
}

/// SHA-1 of a text, to tell whether it changed.
pub(crate) fn hash_text(text: &str) -> String {
    hash(text.as_bytes(), std::io::sink()).map_or_else(|_| String::new(), |hashes| hashes.sha1)
}

pub fn hash_file(path: &Path) -> Result<Hashes> {
    let file = fs::File::open(path).with_context(|| path.display().to_string())?;
    hash(file, std::io::sink())
}

impl Store {
    pub fn open() -> Self {
        Self {
            root: paths::data().join("store"),
        }
    }

    pub fn path(&self, sha512: &str) -> PathBuf {
        self.root.join(&sha512[..2]).join(sha512)
    }

    pub fn has(&self, file: &File) -> bool {
        self.path(&file.sha512)
            .metadata()
            .is_ok_and(|data| data.len() == file.size)
    }

    fn staging(&self) -> Result<PathBuf> {
        use std::sync::atomic::{AtomicU32, Ordering};
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let folder = self.root.join("incoming");
        fs::create_dir_all(&folder)?;
        let number = NEXT.fetch_add(1, Ordering::Relaxed);
        Ok(folder.join(format!("{}-{number}", std::process::id())))
    }

    fn keep(&self, staging: &Path, hashes: &Hashes) -> Result<()> {
        let target = self.path(&hashes.sha512);
        fs::create_dir_all(target.parent().unwrap())?;
        fs::rename(staging, target)?;
        Ok(())
    }

    /// Copies a file into the store. The original is never linked, nor changed.
    pub fn add(&self, path: &Path) -> Result<Hashes> {
        let hashes = hash_file(path)?;
        let target = self.path(&hashes.sha512);
        if !target
            .metadata()
            .is_ok_and(|data| data.len() == hashes.size)
        {
            let staging = self.staging()?;
            fs::copy(path, &staging)?;
            self.keep(&staging, &hashes)?;
        }
        Ok(hashes)
    }

    /// Keeps what is read only if it is the expected file.
    pub fn receive(&self, input: impl Read, file: &File) -> Result<()> {
        let hashes = self.receive_new(input, |hashes| {
            // A lock file may only know one of the two hashes of a CurseForge file.
            if hashes.sha512 != file.sha512 {
                bail!("{} is not the expected file: its hash differs", file.path);
            }
            Ok(())
        })?;
        debug_assert_eq!(hashes.sha512, file.sha512);
        Ok(())
    }

    pub fn receive_new(
        &self,
        input: impl Read,
        check: impl FnOnce(&Hashes) -> Result<()>,
    ) -> Result<Hashes> {
        let staging = self.staging()?;
        let result = fs::File::create(&staging)
            .map_err(anyhow::Error::from)
            .and_then(|output| hash(input, output))
            .and_then(|hashes| {
                check(&hashes)?;
                self.keep(&staging, &hashes)?;
                Ok(hashes)
            });
        if result.is_err() {
            let _ = fs::remove_file(&staging);
        }
        result
    }

    /// Puts a file in an instance, without using more disk space when possible.
    pub fn place(&self, file: &File, target: &Path) -> Result<()> {
        let source = self.path(&file.sha512);
        if hash_file(&source)?.sha512 != file.sha512 {
            // Something wrote into the store through a hardlink.
            fs::remove_file(&source)?;
            bail!("the stored copy of {} was damaged, get it again", file.path);
        }
        fs::create_dir_all(target.parent().context("no parent folder")?)?;
        if target.exists() {
            fs::remove_file(target)?;
        }
        if fs::hard_link(&source, target).is_err() {
            fs::copy(&source, target)?;
        }
        Ok(())
    }
}
