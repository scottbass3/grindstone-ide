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
    "maven.neoforged.net",
    "maven.fabricmc.net",
    "maven.minecraftforge.net",
    "maven.quiltmc.org",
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

/// A file of a form, read while it is sent.
pub struct Part<'a> {
    pub name: &'a str,
    pub path: &'a std::path::Path,
}

/// Sends a form with a JSON field, then files.
pub fn upload<T: DeserializeOwned>(
    url: &str,
    headers: &[(&str, &str)],
    (field, value): (&str, &serde_json::Value),
    files: &[Part],
    sent: impl Fn(u64, u64),
) -> Result<T> {
    let boundary = format!("grindstone-{:032x}", crate::wrapper::now() as u128);
    let mut readers: Box<dyn Read> = Box::new(std::io::empty());
    let mut length = 0;
    let mut text = |readers: Box<dyn Read>, text: String| -> Box<dyn Read> {
        length += text.len() as u64;
        Box::new(readers.chain(std::io::Cursor::new(text)))
    };
    let mut sizes = 0;
    readers = text(
        readers,
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"{field}\"\r\n\
             Content-Type: application/json\r\n\r\n{value}\r\n"
        ),
    );
    for part in files {
        let name = part.path.file_name().context("no file name")?;
        let name = name.to_string_lossy().replace(['"', '\r', '\n'], "_");
        let file = std::fs::File::open(part.path)?;
        sizes += file.metadata()?.len();
        readers = text(
            readers,
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"{}\"; \
                 filename=\"{name}\"\r\nContent-Type: application/octet-stream\r\n\r\n",
                part.name
            ),
        );
        readers = text(Box::new(readers.chain(file)), "\r\n".into());
    }
    readers = text(readers, format!("--{boundary}--\r\n"));
    let kind = format!("multipart/form-data; boundary={boundary}");
    send(url, headers, &kind, readers, length + sizes, sent)
}

/// Sends one file as it is.
pub fn send_file<T: DeserializeOwned>(
    url: &str,
    headers: &[(&str, &str)],
    path: &std::path::Path,
    sent: impl Fn(u64, u64),
) -> Result<T> {
    let file = std::fs::File::open(path)?;
    let total = file.metadata()?.len();
    let kind = "application/octet-stream";
    send(url, headers, kind, file, total, sent)
}

fn send<T: DeserializeOwned>(
    url: &str,
    headers: &[(&str, &str)],
    kind: &str,
    input: impl Read,
    total: u64,
    sent: impl Fn(u64, u64),
) -> Result<T> {
    let mut body = Counted {
        inner: input,
        done: 0,
        report: |done| sent(done, total),
    };
    let mut request = AGENT
        .post(url)
        .header("Content-Type", kind)
        .header("Content-Length", total.to_string());
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let mut response = request
        .config()
        .http_status_as_error(false)
        // The platform checks the whole file before it answers.
        .timeout_recv_response(Some(Duration::from_secs(300)))
        .build()
        .send(ureq::SendBody::from_reader(&mut body))
        .map_err(describe)?;
    let status = response.status();
    let answer = response.body_mut().read_to_string().unwrap_or_default();
    if !status.is_success() {
        let answer: String = answer.chars().take(500).collect();
        bail!("the platform refused the file (error {status}): {answer}");
    }
    serde_json::from_str(&answer).context("the file was sent, but the answer cannot be read")
}

struct Counted<R, F> {
    inner: R,
    done: u64,
    report: F,
}

impl<R: Read, F: Fn(u64)> Read for Counted<R, F> {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        let count = self.inner.read(buffer)?;
        self.done += count as u64;
        (self.report)(self.done);
        Ok(count)
    }
}

/// Hosts of the game, of Java and of the loaders.
const GAME_HOSTS: &[&str] = &[
    "piston-meta.mojang.com",
    "piston-data.mojang.com",
    "launchermeta.mojang.com",
    "launcher.mojang.com",
    "libraries.minecraft.net",
    "resources.download.minecraft.net",
    "maven.neoforged.net",
    "maven.minecraftforge.net",
    "maven.fabricmc.net",
    "meta.fabricmc.net",
    "maven.quiltmc.org",
    "meta.quiltmc.org",
];

/// A file that the game needs, always from the servers of its makers.
pub fn download_game(url: &str) -> Result<impl Read + use<>> {
    if !host(url).is_some_and(|host| GAME_HOSTS.contains(&host)) {
        bail!("the game is not downloaded from this address: {url}");
    }
    let response = AGENT.get(url).call().map_err(describe)?;
    Ok(response.into_body().into_reader())
}

pub fn download(url: &str) -> Result<impl Read + use<>> {
    let host = url
        .strip_prefix("https://")
        .and_then(|rest| rest.split('/').next());
    // Tests answer from this computer.
    let test = std::env::var("GRINDSTONE_FILES").is_ok_and(|base| url.starts_with(&base));
    // Anything else of GitHub can change without notice.
    let release = host == Some("github.com") && url.contains("/releases/download/");
    if !test && !release && !host.is_some_and(|host| FILE_HOSTS.contains(&host)) {
        bail!("files are not downloaded from this address: {url}");
    }
    let response = AGENT.get(url).call().map_err(describe)?;
    Ok(response.into_body().into_reader())
}

/// Host of an https address, without anything that could hide it.
pub fn host(url: &str) -> Option<&str> {
    if let Ok(base) = std::env::var("GRINDSTONE_FILES")
        && url.starts_with(&base)
    {
        return Some("localhost");
    }
    let host = url
        .strip_prefix("https://")?
        .split(['/', '?', '#'])
        .next()?;
    let is_plain = |c: char| c.is_ascii_alphanumeric() || ".-".contains(c);
    (!host.is_empty() && host.chars().all(is_plain)).then_some(host)
}

pub enum Body {
    Empty,
    Text(String),
    File(std::path::PathBuf),
}

/// A request for a plugin. Redirections are not followed: they could lead to a server that
/// the user did not accept.
pub fn exchange(
    method: &str,
    url: &str,
    headers: &[(&str, &str)],
    body: Body,
) -> Result<(u16, String)> {
    let mut request = ureq::http::Request::builder().method(method).uri(url);
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .user_agent(USER_AGENT)
        .timeout_connect(Some(Duration::from_secs(10)))
        .timeout_recv_response(Some(Duration::from_secs(300)))
        .http_status_as_error(false)
        .max_redirects(0)
        .allow_non_standard_methods(true)
        .build()
        .into();
    let answer = match body {
        Body::Empty => agent.run(request.body(())?),
        Body::Text(text) => agent.run(request.body(text)?),
        Body::File(path) => {
            let file = std::fs::File::open(path)?;
            let length = file.metadata()?.len();
            agent.run(request.header("Content-Length", length).body(file)?)
        }
    };
    let mut answer = answer.map_err(describe)?;
    let status = answer.status().as_u16();
    let text = answer
        .body_mut()
        .with_config()
        .limit(16 << 20)
        .read_to_string()?;
    Ok((status, text))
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
