//! Checks made by the shared repository each time the team sends something.

use std::path::PathBuf;

use anyhow::{Result, bail};

use crate::{paths, project::Project};

const PATH: &str = ".github/workflows/pack.yml";

pub const TEMPLATE: &str = include_str!("../templates/github.yml");

/// Copies the template into the project, for its team to adapt it.
pub fn create(project: &Project) -> Result<PathBuf> {
    let path = project.root.join(PATH);
    if path.exists() {
        bail!("{PATH} already exists");
    }
    paths::write(&path, TEMPLATE)?;
    Ok(PATH.into())
}
