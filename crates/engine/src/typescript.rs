//! The TypeScript language server, installed on demand for all projects.

use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
};

use anyhow::{Context as _, Result, bail};
use base64::{Engine as _, prelude::BASE64_STANDARD};
use sha2::{Digest, Sha512};

use crate::{http, paths};

const VERSION: &str = "7.1.2";
/// For the user to agree to the download.
pub const SIZE: &str = "about 10 MB";

/// SHA-512 published by the npm registry for each system.
const HASHES: &[(&str, &str, &str, &str)] = &[
    (
        "linux",
        "x86_64",
        "linux-x64",
        "LSv/JtN5OWFCbptROBUlqgGaYF1f7oF8jDCvrZiGIUQJZZEfCWI6QPVzV3L/o8at0PavPSzrjVhfUPdpJvg0cg==",
    ),
    (
        "linux",
        "aarch64",
        "linux-arm64",
        "zq0kYEeJC23DfgGqh8muxOJEAhNxbWpsHpjz1iSex7sO7mX5tGZsLPmIGQO7IkJPQYNLxSQRX4FHpvH094uT1w==",
    ),
    (
        "macos",
        "aarch64",
        "darwin-arm64",
        "ROVgh8dtipoZEPF/9iT0KXjmSYYqEvJkE0lZ04hCOXuJM7aaZk/cqorkjTTxTg5flNNmgTkinIMKLso7xsqQAA==",
    ),
    (
        "macos",
        "x86_64",
        "darwin-x64",
        "M6lYqP/RRk/R7qhC1/1w529Ta9j+xPmPC07VVqJffPRDcSeV6gapFu3z6kpjv8pt5D3ukjjonG7OZ+6laa4A9Q==",
    ),
    (
        "windows",
        "x86_64",
        "win32-x64",
        "SNVdGaIOq1Ju3DwgbFp6ZgO3mLjR2Glav8VZkTVcfl3yrVVnU5XXKHLHzSNuuQzh/eB72A/+ekqeJ3vr8ofvgQ==",
    ),
];

fn folder() -> PathBuf {
    paths::data()
        .join("tools")
        .join(format!("typescript-{VERSION}"))
}

pub fn server() -> PathBuf {
    folder().join(format!("lib/tsc{}", std::env::consts::EXE_SUFFIX))
}

pub fn is_installed() -> bool {
    server().is_file()
}

pub fn install() -> Result<()> {
    let (_, _, target, hash) = HASHES
        .iter()
        .find(|(system, processor, ..)| {
            (*system, *processor) == (std::env::consts::OS, std::env::consts::ARCH)
        })
        .context("TypeScript is not available for this system")?;
    let url = format!(
        "https://registry.npmjs.org/@typescript/typescript-{target}/-/typescript-{target}-{VERSION}.tgz"
    );
    let mut archive = Vec::new();
    http::download(&url)?
        .take(200 << 20)
        .read_to_end(&mut archive)?;
    unpack(&archive, hash, &folder())
}

fn unpack(archive: &[u8], hash: &str, target: &Path) -> Result<()> {
    if BASE64_STANDARD.encode(Sha512::digest(archive)) != hash {
        bail!("the downloaded file is not the expected one");
    }
    let staging = target.with_extension("new");
    if staging.exists() {
        fs::remove_dir_all(&staging)?;
    }
    // Everything in an npm package is inside a folder named "package".
    tar::Archive::new(flate2::read::GzDecoder::new(archive)).unpack(&staging)?;
    if target.exists() {
        fs::remove_dir_all(target)?;
    }
    fs::rename(staging.join("package"), target)?;
    fs::remove_dir_all(staging)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_expected_archive_is_unpacked() {
        let mut builder = tar::Builder::new(flate2::write::GzEncoder::new(
            Vec::new(),
            flate2::Compression::fast(),
        ));
        let mut header = tar::Header::new_gnu();
        header.set_size(2);
        header.set_mode(0o755);
        builder
            .append_data(&mut header, "package/lib/tsc", &b"ok"[..])
            .unwrap();
        let archive = builder.into_inner().unwrap().finish().unwrap();
        let folder = tempfile::tempdir().unwrap();
        let target = folder.path().join("typescript-1.0.0");
        assert!(unpack(&archive, "wrong", &target).is_err());
        assert!(!target.exists());
        let hash = BASE64_STANDARD.encode(Sha512::digest(&archive));
        unpack(&archive, &hash, &target).unwrap();
        assert_eq!(fs::read(target.join("lib/tsc")).unwrap(), b"ok");
    }
}
