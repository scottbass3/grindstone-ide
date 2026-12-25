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
    let total = length + sizes;
    let mut body = Counted {
        inner: readers,
        done: 0,
        report: |done| sent(done, total),
    };

    let mut request = AGENT
        .post(url)
        .header(
            "Content-Type",
            format!("multipart/form-data; boundary={boundary}"),
        )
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
