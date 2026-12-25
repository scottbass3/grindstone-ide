//! A branch opened in its own folder, with its own instance, to try it without
//! touching the current work.

use std::{
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context as _, Result, bail};
use sha2::{Digest as _, Sha256};

use crate::{
    git::Repository,
    launcher::Launcher,
    pack::slug,
    paths,
    project::Project,
    run::{self, Instance},
};

fn library() -> PathBuf {
    paths::data().join("trials")
}

/// Two projects can have the same name.
fn folder(root: &Path, branch: &str) -> PathBuf {
    let hash = Sha256::digest(root.to_string_lossy().as_bytes());
    let project = format!(
        "{:02x}{:02x}{:02x}{:02x}",
        hash[0], hash[1], hash[2], hash[3]
    );
    library().join(project).join(slug(branch))
}

/// Folder of the copy, ready to be opened as a project.
pub fn open(project: &Project, branch: &str) -> Result<PathBuf> {
    let repository = Repository::new(&project.root);
    let folder = folder(&repository.main_folder()?, branch);
    repository.open_aside(branch, &folder)?;
    let mut copy = Project::open(&folder)?;
    copy.local.prism.clone_from(&project.local.prism);
    copy.local.trial = Some(branch.to_owned());
    copy.save_local()?;
    Ok(folder)
}

/// Deletes a copy and its instance, with the worlds in it. The branch stays.
pub fn close(project: &Project, launcher: Option<&Launcher>) -> Result<()> {
    if project.local.trial.is_none() || !project.root.starts_with(library().canonicalize()?) {
        bail!("This project is not a copy made to try a branch");
    }
    let repository = Repository::new(&project.root);
    if !repository.changes()?.is_empty() {
        bail!("Save a version of the changes of this copy first");
    }
    let instance = launcher.and_then(|launcher| Instance::find(project, launcher));
    if let Some(instance) = &instance {
        if run::running(&instance.folder).is_some() {
            bail!("Close the game first");
        }
        fs::remove_dir_all(&instance.folder).context("The instance cannot be deleted")?;
    }
    Repository::new(&repository.main_folder()?).close_aside(&project.root)
}
