//! A small flat world, for the game to open without asking anything.

use std::{
    fs::{self, File},
    io::{Read as _, Write as _},
    path::Path,
};

use anyhow::Result;
use serde_json::Value;

/// Version of the format of worlds, for a version of the game.
fn data_version(prism: &Path, minecraft: &str) -> Option<i32> {
    let jar = prism.join(format!(
        "libraries/com/mojang/minecraft/{minecraft}/minecraft-{minecraft}-client.jar"
    ));
    let mut archive = zip::ZipArchive::new(File::open(jar).ok()?).ok()?;
    let mut text = String::new();
    archive
        .by_name("version.json")
        .ok()?
        .read_to_string(&mut text)
        .ok()?;
    let version: Value = serde_json::from_str(&text).ok()?;
    i32::try_from(version["world_version"].as_i64()?).ok()
}

enum Tag {
    Byte(i8),
    Int(i32),
    Long(i64),
    Text(&'static str),
    List(Vec<Tag>),
    Compound(Vec<(&'static str, Tag)>),
}

impl Tag {
    fn id(&self) -> u8 {
        match self {
            Tag::Byte(_) => 1,
            Tag::Int(_) => 3,
            Tag::Long(_) => 4,
            Tag::Text(_) => 8,
            Tag::List(_) => 9,
            Tag::Compound(_) => 10,
        }
    }

    fn write(&self, output: &mut Vec<u8>) {
        match self {
            Tag::Byte(value) => output.extend(value.to_be_bytes()),
            Tag::Int(value) => output.extend(value.to_be_bytes()),
            Tag::Long(value) => output.extend(value.to_be_bytes()),
            Tag::Text(value) => text(value, output),
            Tag::List(items) => {
                output.push(items.first().map_or(0, Tag::id));
                output.extend((items.len() as i32).to_be_bytes());
                for item in items {
                    item.write(output);
                }
            }
            Tag::Compound(entries) => {
                for (name, value) in entries {
                    output.push(value.id());
                    text(name, output);
                    value.write(output);
                }
                output.push(0);
            }
        }
    }
}

fn text(value: &str, output: &mut Vec<u8>) {
    output.extend((value.len() as u16).to_be_bytes());
    output.extend(value.as_bytes());
}

fn level(data_version: Option<i32>) -> Vec<u8> {
    use Tag::*;
    let layer = |block, height| Compound(vec![("block", Text(block)), ("height", Int(height))]);
    let noise = |settings, source| {
        Compound(vec![
            ("type", Text("minecraft:noise")),
            ("settings", Text(settings)),
            ("biome_source", source),
        ])
    };
    let dimension =
        |kind, generator| Compound(vec![("type", Text(kind)), ("generator", generator)]);
    let flat = Compound(vec![
        ("biome", Text("minecraft:plains")),
        ("lakes", Byte(0)),
        ("features", Byte(0)),
        (
            "layers",
            List(vec![
                layer("minecraft:bedrock", 1),
                layer("minecraft:grass_block", 1),
            ]),
        ),
        ("structure_overrides", List(Vec::new())),
    ]);
    let nether = Compound(vec![
        ("type", Text("minecraft:multi_noise")),
        ("preset", Text("minecraft:nether")),
    ]);
    let end = Compound(vec![("type", Text("minecraft:the_end"))]);
    let dimensions = Compound(vec![
        (
            "minecraft:overworld",
            dimension(
                "minecraft:overworld",
                Compound(vec![("type", Text("minecraft:flat")), ("settings", flat)]),
            ),
        ),
        (
            "minecraft:the_nether",
            dimension("minecraft:the_nether", noise("minecraft:nether", nether)),
        ),
        (
            "minecraft:the_end",
            dimension("minecraft:the_end", noise("minecraft:end", end)),
        ),
    ]);
    let mut data = vec![
        ("LevelName", Text("Grindstone test")),
        ("version", Int(19133)),
        ("GameType", Int(1)),
        ("allowCommands", Byte(1)),
        ("initialized", Byte(0)),
        ("Difficulty", Byte(0)),
        (
            "WorldGenSettings",
            Compound(vec![
                ("seed", Long(1)),
                ("generate_features", Byte(0)),
                ("bonus_chest", Byte(0)),
                ("dimensions", dimensions),
            ]),
        ),
    ];
    if let Some(version) = data_version {
        data.push(("DataVersion", Int(version)));
        let details = vec![
            ("Id", Int(version)),
            ("Series", Text("main")),
            ("Snapshot", Byte(0)),
        ];
        data.push(("Version", Compound(details)));
    }
    let mut output = vec![10, 0, 0];
    Compound(vec![("Data", Compound(data))]).write(&mut output);
    output
}

/// `prism` is where the game was downloaded.
pub fn create(folder: &Path, prism: &Path, minecraft: &str) -> Result<()> {
    fs::create_dir_all(folder)?;
    let file = File::create(folder.join("level.dat"))?;
    let mut encoder = flate2::write::GzEncoder::new(file, flate2::Compression::default());
    encoder.write_all(&level(data_version(prism, minecraft)))?;
    encoder.finish()?;
    Ok(())
}
