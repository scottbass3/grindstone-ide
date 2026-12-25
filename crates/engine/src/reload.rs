//! Asks the running game to read scripts and data again, through the web server that
//! KubeJS opens on this computer.

use std::{fs, path::Path, time::Duration};

use anyhow::{Context as _, Result, bail};
use serde::Deserialize;

use crate::{sync::Reload, wrapper::Run};

const SETTINGS: &str = "kubejs/config/web_server.json";
const STARTED: &str = "Started the local web server at http://localhost:";

#[derive(Deserialize)]
struct WebServer {
    enabled: bool,
    port: u16,
    #[serde(default)]
    auth: String,
}

/// KubeJS takes the next free port when its own is already used.
fn actual_port(instance: &Path) -> Option<u16> {
    let log = fs::read(Run::of(instance).folder.join("output.log")).ok()?;
    port(&String::from_utf8_lossy(&log))
}

fn port(log: &str) -> Option<u16> {
    let rest = &log[log.rfind(STARTED)? + STARTED.len()..];
    let digits = rest.len() - rest.trim_start_matches(|c: char| c.is_ascii_digit()).len();
    rest[..digits].parse().ok()
}

/// `game` is the game folder of the instance.
pub fn request(instance: &Path, game: &Path, what: Reload) -> Result<()> {
    let target = match what {
        Reload::Server => "server",
        Reload::Client => "client",
        Reload::Assets => bail!("Press F3 + T in the game to reload its textures and names"),
        Reload::Restart => bail!("Startup scripts are only read when the game starts"),
    };
    let text = fs::read_to_string(game.join(SETTINGS))
        .context("KubeJS cannot be asked to reload: type /reload in the game")?;
    let settings: WebServer =
        serde_json::from_str(&text).context("The web server settings of KubeJS cannot be read")?;
    if !settings.enabled {
        bail!("The web server of KubeJS is turned off: type /reload in the game");
    }
    let port = actual_port(instance).unwrap_or(settings.port);
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(90)))
        // The access code must not leave this computer.
        .proxy(None)
        .max_redirects(0)
        .build()
        .into();
    agent
        .post(format!("http://127.0.0.1:{port}/api/reload/{target}"))
        .header("Authorization", format!("Bearer {}", settings.auth))
        .send_empty()
        .map_err(|error| match error {
            ureq::Error::StatusCode(code) => {
                anyhow::anyhow!("KubeJS refused to reload (error {code})")
            }
            _ => anyhow::anyhow!("The game did not answer: type /reload in the game"),
        })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_last_port_is_used() {
        let log = "[a] Started the local web server at http://localhost:61423\n\
                   [b] Started the local web server at http://localhost:61425\nmore";
        assert_eq!(port(log), Some(61425));
        assert_eq!(port("nothing"), None);
    }
}
