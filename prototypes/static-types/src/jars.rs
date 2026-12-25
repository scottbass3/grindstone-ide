use std::{
    collections::HashMap,
    fs::File,
    io::{Cursor, Read},
    path::{Path, PathBuf},
    sync::Arc,
};

use anyhow::{Context as _, Result, bail};
use memmap2::Mmap;
use rayon::prelude::*;
use zip::ZipArchive;

#[derive(Clone)]
pub enum Bytes {
    Mapped(Arc<Mmap>),
    Owned(Arc<Vec<u8>>),
}

impl AsRef<[u8]> for Bytes {
    fn as_ref(&self) -> &[u8] {
        match self {
            Bytes::Mapped(map) => map,
            Bytes::Owned(vec) => vec,
        }
    }
}

pub struct Jar {
    pub name: String,
    pub entries: Vec<String>,
    archive: ZipArchive<Cursor<Bytes>>,
}

impl Jar {
    pub fn read(&self, entry: &str) -> Option<Vec<u8>> {
        // Cloning an archive only clones its shared index.
        let mut archive = self.archive.clone();
        let mut file = archive.by_name(entry).ok()?;
        let mut data = Vec::with_capacity(file.size() as usize);
        file.read_to_end(&mut data).ok()?;
        Some(data)
    }

    pub fn read_text(&self, entry: &str) -> Option<String> {
        self.read(entry)
            .map(|data| String::from_utf8_lossy(&data).into_owned())
    }
}

fn open(name: String, bytes: Bytes) -> Result<Vec<Jar>> {
    let archive = ZipArchive::new(Cursor::new(bytes)).with_context(|| name.clone())?;
    let entries: Vec<String> = archive
        .file_names()
        .filter(|entry| !entry.ends_with('/'))
        .map(str::to_owned)
        .collect();
    let jar = Jar {
        name,
        entries,
        archive,
    };
    let nested: Vec<Jar> = jar
        .entries
        .iter()
        .filter(|entry| entry.starts_with("META-INF/") && entry.ends_with(".jar"))
        .filter_map(|entry| {
            let data = jar.read(entry)?;
            open(
                format!("{}!{entry}", jar.name),
                Bytes::Owned(Arc::new(data)),
            )
            .ok()
        })
        .flatten()
        .collect();
    Ok(std::iter::once(jar).chain(nested).collect())
}

/// Jars listed first win when a class or a resource exists twice.
pub fn open_all(paths: &[PathBuf]) -> Vec<Jar> {
    paths
        .par_iter()
        .map(|path| {
            let map = File::open(path)
                .map_err(anyhow::Error::from)
                .and_then(|file| Ok(unsafe { Mmap::map(&file) }?));
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            match map.and_then(|map| open(name, Bytes::Mapped(Arc::new(map)))) {
                Ok(jars) => jars,
                Err(error) => {
                    eprintln!("skipped {}: {error:#}", path.display());
                    Vec::new()
                }
            }
        })
        .collect::<Vec<_>>()
        .into_iter()
        .flatten()
        .collect()
}

/// Reader for the `lib/modules` file of a Java runtime (jimage format).
pub struct JavaRuntime {
    map: Mmap,
    data_start: usize,
    classes: HashMap<String, [usize; 3]>,
}

impl JavaRuntime {
    pub fn open(path: &Path) -> Result<Self> {
        let map = unsafe { Mmap::map(&File::open(path)?) }?;
        let u32_at = |at: usize| u32::from_le_bytes(map[at..at + 4].try_into().unwrap()) as usize;
        if u32_at(0) != 0xcafe_dada {
            bail!("{} is not a little-endian jimage", path.display());
        }
        let (table, locations_size, strings_size) = (u32_at(16), u32_at(20), u32_at(24));
        let offsets = 28 + 4 * table;
        let locations = offsets + 4 * table;
        let strings = locations + locations_size;
        let string = |at: usize| {
            let bytes = &map[strings + at..];
            let end = bytes.iter().position(|byte| *byte == 0).unwrap_or(0);
            String::from_utf8_lossy(&bytes[..end]).into_owned()
        };
        let mut classes = HashMap::new();
        for index in 0..table {
            let mut at = locations + u32_at(offsets + 4 * index);
            let mut attributes = [0usize; 8];
            while map[at] >> 3 != 0 {
                let length = (map[at] & 7) as usize + 1;
                attributes[(map[at] >> 3) as usize] = map[at + 1..at + 1 + length]
                    .iter()
                    .fold(0, |value, byte| value << 8 | *byte as usize);
                at += 1 + length;
            }
            let [_, module, parent, base, extension, offset, compressed, size] = attributes;
            if string(module) == "java.base" && string(extension) == "class" {
                classes.insert(
                    format!("{}/{}", string(parent), string(base)),
                    [offset, compressed, size],
                );
            }
        }
        Ok(Self {
            data_start: strings + strings_size,
            classes,
            map,
        })
    }

    pub fn read(&self, class: &str) -> Option<Vec<u8>> {
        const RESOURCE_HEADER: usize = 29;
        let [offset, compressed, size] = *self.classes.get(class)?;
        let start = self.data_start + offset;
        if compressed == 0 {
            return Some(self.map[start..start + size].to_vec());
        }
        let mut data = Vec::with_capacity(size);
        flate2::read::ZlibDecoder::new(&self.map[start + RESOURCE_HEADER..start + compressed])
            .read_to_end(&mut data)
            .ok()?;
        Some(data)
    }
}
