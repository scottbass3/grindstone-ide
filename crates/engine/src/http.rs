//! Requests to the platforms.

use std::{io::Read, sync::LazyLock, time::Duration};

use anyhow::{Context as _, Result, bail};
use serde::{Serialize, de::DeserializeOwned};

const USER_AGENT: &str = concat!("minecraft-modpack-ide/", env!("CARGO_PKG_VERSION"));

static AGENT: LazyLock<ureq::Agent> = LazyLock::new(|| {
    ureq::Agent::config_builder()
        .user_agent(USER_AGENT)
        .timeout_connect(Some(Duration::from_secs(10)))
        .timeout_recv_response(Some(Duration::from_secs(30)))
        .build()
        .into()
});

/// Hosts a project may download files from: `pack.lock` can come from anyone.
const FILE_HOSTS: &[&str] = &[
    "cdn.modrinth.com",
    "edge.forgecdn.net",
    "mediafilez.forgecdn.net",
    "registry.npmjs.org",
];

fn describe(error: ureq::Error) -> anyhow::Error {
    match error {
        ureq::Error::StatusCode(401 | 403) => anyhow::anyhow!("access refused by the platform"),
        ureq::Error::StatusCode(404) => anyhow::anyhow!("not found on the platform"),
        ureq::Error::StatusCode(429) => anyhow::anyhow!("too many requests, try again in a minute"),
        ureq::Error::StatusCode(code) => anyhow::anyhow!("the platform answered with error {code}"),
        error => anyhow::Error::from(error).context("the platform cannot be reached"),
    }
}

pub fn get<T: DeserializeOwned>(url: &str, headers: &[(&str, &str)]) -> Result<T> {
    let mut request = AGENT.get(url);
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let mut response = request.call().map_err(describe)?;
    response
        .body_mut()
        .with_config()
        .limit(64 << 20)
        .read_json()
        .context("unexpected answer from the platform")
}

pub fn post<T: DeserializeOwned>(
    url: &str,
    headers: &[(&str, &str)],
    body: &impl Serialize,
) -> Result<T> {
    let mut request = AGENT.post(url);
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let mut response = request.send_json(body).map_err(describe)?;
    response
        .body_mut()
        .with_config()
        .limit(64 << 20)
        .read_json()
        .context("unexpected answer from the platform")
}

pub fn download(url: &str) -> Result<impl Read + use<>> {
    let host = url
        .strip_prefix("https://")
        .and_then(|rest| rest.split('/').next());
    // Tests answer from this computer.
    let test = std::env::var("GRINDSTONE_FILES").is_ok_and(|base| url.starts_with(&base));
    if !test && !host.is_some_and(|host| FILE_HOSTS.contains(&host)) {
        bail!("files are not downloaded from this address: {url}");
    }
    let response = AGENT.get(url).call().map_err(describe)?;
    Ok(response.into_body().into_reader())
}

/// Encodes a value placed in a URL.
pub fn encode(text: &str) -> String {
    text.bytes()
        .map(|byte| match byte {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (byte as char).to_string()
            }
            _ => format!("%{byte:02X}"),
        })
        .collect()
}
