//! Types for KubeJS scripts.

use std::{fs, path::Path};

use anyhow::{Result, bail};
use serde_json::json;

use crate::{pack::Loader, paths, project::Project};

pub use grindstone_kube_types::Report;

const FOLDERS: [(&str, &str); 3] = [
    ("server_scripts", "server"),
    ("client_scripts", "client"),
    ("startup_scripts", "startup"),
];

/// Generates the types from the jars of the instance.
pub fn generate_types(project: &Project, prism: &Path, game: &Path) -> Result<Report> {
    if project.manifest.loader != Loader::NeoForge {
        bail!("Types can only be generated for NeoForge for now");
    }
    let report = grindstone_kube_types::generate(
        prism,
        &game.join("mods"),
        &project.content().join("kubejs"),
        &project.manifest.minecraft,
        &project.manifest.loader_version,
        &project.content().join(".probe"),
    )?;
    // The allocator would otherwise keep hundreds of megabytes.
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    unsafe {
        libc::malloc_trim(0);
    }
    configure(project)?;
    Ok(report)
}

/// Tells the script checker where the types are, like ProbeJS does.
fn configure(project: &Project) -> Result<()> {
    for (folder, side) in FOLDERS {
        let folder = project.content().join("kubejs").join(folder);
        let path = folder.join("jsconfig.json");
        if !folder.is_dir() || path.exists() {
            continue;
        }
        let types = "../../.probe";
        let mut aliases = serde_json::Map::new();
        for name in ["@package", &format!("@side-only/{side}"), "@special"] {
            aliases.insert(name.to_owned(), json!([format!("{types}/{name}")]));
            aliases.insert(format!("{name}/*"), json!([format!("{types}/{name}/*")]));
        }
        let config = json!({
            "compilerOptions": {
                "checkJs": false,
                "skipLibCheck": true,
                "target": "ES2022",
                "lib": ["ES2022"],
                "module": "nodenext",
                "moduleResolution": "nodenext",
                "paths": aliases,
            },
            "typeAcquisition": { "enable": false },
            "include": [
                "./**/*.js",
                "./**/*.d.ts",
                format!("{types}/@package/**/*.d.ts"),
                format!("{types}/@side-only/{side}/**/*.d.ts"),
                format!("{types}/@special/**/*.d.ts"),
            ],
        });
        paths::write(&path, serde_json::to_string_pretty(&config)? + "\n")?;
    }
    Ok(())
}

pub fn has_scripts(project: &Project) -> bool {
    fs::read_dir(project.content().join("kubejs")).is_ok_and(|mut files| files.next().is_some())
}

pub fn has_types(project: &Project) -> bool {
    project.content().join(".probe").is_dir()
}
