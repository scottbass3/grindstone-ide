//! Everything Grindstone IDE does, without its interface.

pub mod crash;
pub mod curseforge;
pub mod edit;
pub mod git;
pub mod http;
pub mod import;
pub mod jar;
pub mod log;
pub mod modrinth;
pub mod mods;
pub mod pack;
pub mod paths;
pub mod prism;
pub mod problems;
pub mod project;
pub mod run;
pub mod scripts;
pub mod store;
pub mod sync;
pub mod typescript;
pub mod version;
pub mod wrapper;

/// Work done so far and in total, with what is being done.
pub type Progress<'a> = &'a (dyn Fn(usize, usize, &str) + Sync);

pub fn silent(_: usize, _: usize, _: &str) {}
