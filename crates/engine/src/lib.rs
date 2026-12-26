//! Everything Grindstone IDE does, without its interface.

pub mod account;
pub mod archive;
pub mod bisect;
pub mod changelog;
pub mod ci;
pub mod compat;
pub mod crash;
pub mod curseforge;
pub mod defaults;
pub mod deploy;
pub mod edit;
pub mod export;
pub mod game;
pub mod git;
pub mod github;
pub mod http;
pub mod import;
pub mod index;
pub mod jar;
pub mod java;
pub mod lab;
pub mod launcher;
pub mod log;
pub mod merge;
pub mod modrinth;
pub mod mods;
pub mod pack;
pub mod paths;
pub mod plugin;
pub mod prism;
pub mod problems;
pub mod project;
pub mod publish;
pub mod reload;
pub mod rights;
pub mod run;
pub mod scripts;
pub mod secrets;
pub mod server;
pub mod side;
pub mod store;
pub mod summary;
pub mod sync;
pub mod trial;
pub mod typescript;
pub mod variant;
pub mod version;
pub mod watch;
pub mod world;
pub mod wrapper;

/// Work done so far and in total, with what is being done.
pub type Progress<'a> = &'a (dyn Fn(usize, usize, &str) + Sync);

pub fn silent(_: usize, _: usize, _: &str) {}

/// The allocator would otherwise keep hundreds of megabytes after reading every jar.
fn release_memory() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    unsafe {
        libc::malloc_trim(0);
    }
}
