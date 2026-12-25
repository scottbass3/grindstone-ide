mod log;
mod monitor;
mod prism;
mod wrapper;

use std::{ffi::OsString, path::Path, time::Instant};

use anyhow::{Context as _, Result, bail};

use log::Level;
use monitor::Monitor;
use prism::{NewInstance, Prism};
use wrapper::Run;

const USAGE: &str = "usage:
  launch-prototype create <prism folder> <instance> <project folder> <minecraft> <neoforge> [memory in MB]
  launch-prototype launch <prism folder> <instance> [--level <level>] [Prism options, such as --world <name>]
  launch-prototype follow <prism folder> <instance> [--level <level>]
  launch-prototype stop <prism folder> <instance>";

fn main() -> Result<()> {
    let arguments: Vec<OsString> = std::env::args_os().skip(1).collect();
    if arguments.first().is_some_and(|command| command == "wrap") {
        std::process::exit(wrapper::run(&arguments[1..])?);
    }

    let mut arguments: Vec<String> = arguments
        .into_iter()
        .map(|argument| argument.into_string().ok().context("non-UTF-8 argument"))
        .collect::<Result<_>>()?;
    let mut level = Level::Info;
    if let Some(at) = arguments.iter().position(|argument| argument == "--level") {
        level = arguments
            .get(at + 1)
            .and_then(|text| Level::parse(text))
            .context(USAGE)?;
        arguments.drain(at..at + 2);
    }
    let [command, prism, id, rest @ ..] = arguments.as_slice() else {
        bail!(USAGE);
    };
    let prism = Prism::open(Path::new(prism))?;
    let instance = prism.instance(id)?;
    let monitor = Monitor {
        instance: &instance,
        level,
        start: Instant::now(),
    };

    match (command.as_str(), rest) {
        ("create", [source, minecraft, neoforge, memory @ ..]) => {
            let folder = prism.create(&NewInstance {
                id,
                minecraft,
                neoforge,
                memory: memory.first().map_or(Ok(4096), |text| text.parse())?,
                source: Path::new(source),
            })?;
            println!("created {}", folder.display());
        }
        ("launch", options) => {
            if monitor::running(&instance).is_some() {
                bail!("the game is already running in this instance");
            }
            let before = Run::of(&instance).events().into_iter().next();
            let mut child = prism.launch(id, options)?;
            monitor.wait_for_game(&prism, &mut child, before)?;
            monitor.follow()?;
        }
        ("follow", []) => monitor.follow()?,
        ("stop", []) => monitor::stop(&instance)?,
        _ => bail!(USAGE),
    }
    Ok(())
}
