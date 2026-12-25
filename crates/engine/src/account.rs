//! Signing in with the Microsoft account that owns Minecraft. Passwords are typed on
//! Microsoft's website, never here.

use std::{
    fs,
    path::PathBuf,
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::{Context as _, Result, bail};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};

use crate::{http, paths, secrets::Secret};

/// Number of the application, given by Microsoft. It is not a secret, but another
/// application's must not be used.
const CLIENT: Option<&str> = option_env!("GRINDSTONE_MICROSOFT_CLIENT");
const SCOPE: &str = "XboxLive.signin offline_access";

pub fn client() -> Option<String> {
    #[cfg(debug_assertions)]
    if let Ok(client) = std::env::var("GRINDSTONE_MICROSOFT_CLIENT") {
        return Some(client);
    }
    CLIENT.filter(|id| !id.is_empty()).map(str::to_owned)
}

const NOT_REGISTERED: &str = "This build of Grindstone IDE cannot sign in yet: Microsoft and \
     Mojang have to accept the application first. Prism Launcher can be used meanwhile";

/// Tests answer from this computer, which released builds refuse: tokens are sent there.
fn url(official: &str) -> String {
    #[cfg(debug_assertions)]
    if let Ok(base) = std::env::var("GRINDSTONE_ACCOUNTS") {
        let path = official.trim_start_matches("https://");
        return format!("{base}/{path}");
    }
    official.to_owned()
}

/// What the account is, without anything secret.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Profile {
    pub name: String,
    pub id: String,
}

/// Everything the game needs to play online.
#[derive(Clone)]
pub struct Session {
    pub profile: Profile,
    pub token: String,
    expires: Instant,
}

impl std::fmt::Debug for Session {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.debug_tuple("Session").field(&self.profile.name).finish()
    }
}

/// Only in memory: it opens the account until it expires.
static CURRENT: Mutex<Option<Session>> = Mutex::new(None);

fn path() -> PathBuf {
    paths::data().join("account.json")
}

/// The account that signed in on this computer.
pub fn current() -> Option<Profile> {
    serde_json::from_str(&fs::read_to_string(path()).ok()?).ok()
}

pub fn sign_out() -> Result<()> {
    *CURRENT.lock().unwrap() = None;
    Secret::MicrosoftSession.save("")?;
    match fs::remove_file(path()) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error.into()),
        _ => Ok(()),
    }
}

/// What to do on Microsoft's website.
#[derive(Clone, Deserialize)]
pub struct Invitation {
    pub user_code: String,
    pub verification_uri: String,
    device_code: String,
    expires_in: u64,
    interval: u64,
}

#[derive(Deserialize)]
struct Tokens {
    access_token: String,
    refresh_token: String,
}

fn form(address: &str, fields: &[(&str, &str)]) -> Result<(u16, String)> {
    let text: Vec<String> = fields
        .iter()
        .map(|(name, value)| format!("{name}={}", http::encode(value)))
        .collect();
    let headers = [("Content-Type", "application/x-www-form-urlencoded")];
    http::exchange(
        "POST",
        &url(address),
        &headers,
        http::Body::Text(text.join("&")),
    )
}

fn parse<T: DeserializeOwned>(text: &str) -> Result<T> {
    // The text can hold a token, which must not end up in a message.
    serde_json::from_str(text)
        .ok()
        .context("Microsoft gave an unexpected answer")
}

pub fn invite() -> Result<Invitation> {
    let client = client().context(NOT_REGISTERED)?;
    let (status, text) = form(
        "https://login.microsoftonline.com/consumers/oauth2/v2.0/devicecode",
        &[("client_id", &client), ("scope", SCOPE)],
    )?;
    if status != 200 {
        bail!("Microsoft refused to start the sign-in (error {status})");
    }
    let invitation: Invitation = parse(&text)?;
    // It is opened in the browser.
    if !invitation.verification_uri.starts_with("https://") {
        bail!("Microsoft gave an unexpected answer");
    }
    Ok(invitation)
}

/// Waits for the user to accept on the website.
pub fn wait(invitation: &Invitation, cancel: &AtomicBool) -> Result<Profile> {
    let client = client().context(NOT_REGISTERED)?;
    let end = Instant::now() + Duration::from_secs(invitation.expires_in);
    let mut interval = Duration::from_secs(invitation.interval.max(1));
    loop {
        let next = Instant::now() + interval;
        while Instant::now() < next {
            if cancel.load(Ordering::Relaxed) {
                bail!("The sign-in was cancelled");
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        if Instant::now() > end {
            bail!("The code has expired: start again");
        }
        let (status, text) = form(
            "https://login.microsoftonline.com/consumers/oauth2/v2.0/token",
            &[
                ("client_id", &client),
                ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
                ("device_code", &invitation.device_code),
            ],
        )?;
        if status == 200 {
            return Ok(open(parse(&text)?)?.profile);
        }
        let answer: Value = parse(&text)?;
        match answer["error"].as_str().unwrap_or_default() {
            "authorization_pending" => {}
            "slow_down" => interval += Duration::from_secs(5),
            "authorization_declined" => bail!("The sign-in was refused on Microsoft's website"),
            "expired_token" => bail!("The code has expired: start again"),
            error => bail!("Microsoft refused the sign-in: {error}"),
        }
    }
}

/// The current session, renewed if needed.
pub fn session() -> Result<Session> {
    if let Some(session) = CURRENT.lock().unwrap().as_ref()
        && session.expires > Instant::now()
    {
        return Ok(session.clone());
    }
    let client = client().context(NOT_REGISTERED)?;
    let known = Secret::MicrosoftSession
        .read()
        .context("Sign in with your Microsoft account first")?;
    let (status, text) = form(
        "https://login.microsoftonline.com/consumers/oauth2/v2.0/token",
        &[
            ("client_id", &client),
            ("grant_type", "refresh_token"),
            ("refresh_token", &known),
            ("scope", SCOPE),
        ],
    )?;
    match status {
        200 => open(parse(&text)?),
        400 | 401 => bail!("The session has expired: sign in again"),
        _ => bail!("Microsoft did not renew the session (error {status})"),
    }
}

fn post(address: &str, body: &Value) -> Result<(u16, String)> {
    let headers = [
        ("Content-Type", "application/json"),
        ("Accept", "application/json"),
    ];
    http::exchange(
        "POST",
        &url(address),
        &headers,
        http::Body::Text(body.to_string()),
    )
}

/// Reasons that Xbox gives with a number.
fn xbox_reason(number: u64) -> String {
    match number {
        2148916227 => "This account is banned from Xbox".into(),
        2148916233 => "This account has no Xbox profile yet: create one on xbox.com, with the \
                       name of a player, then sign in again"
            .into(),
        2148916235 => "Xbox is not available in the country of this account".into(),
        2148916236 | 2148916237 => "Xbox wants to check the age of this account first, on \
                                    xbox.com"
            .into(),
        2148916238 => "This account belongs to a child: an adult has to add it to a family on \
                       Microsoft's website"
            .into(),
        _ => format!("Xbox refused this account (error {number})"),
    }
}

/// From Microsoft to Xbox, then to Minecraft.
fn open(tokens: Tokens) -> Result<Session> {
    #[derive(Deserialize)]
    #[serde(rename_all = "PascalCase")]
    struct Xbox {
        token: String,
        #[serde(default)]
        display_claims: Value,
    }
    #[derive(Deserialize)]
    struct Minecraft {
        access_token: String,
        expires_in: u64,
    }

    let (status, text) = post(
        "https://user.auth.xboxlive.com/user/authenticate",
        &json!({
            "Properties": {
                "AuthMethod": "RPS",
                "SiteName": "user.auth.xboxlive.com",
                "RpsTicket": format!("d={}", tokens.access_token),
            },
            "RelyingParty": "http://auth.xboxlive.com",
            "TokenType": "JWT",
        }),
    )?;
    if status != 200 {
        bail!("Xbox did not accept the sign-in (error {status})");
    }
    let user: Xbox = parse(&text)?;
    let (status, text) = post(
        "https://xsts.auth.xboxlive.com/xsts/authorize",
        &json!({
            "Properties": { "SandboxId": "RETAIL", "UserTokens": [user.token] },
            "RelyingParty": "rp://api.minecraftservices.com/",
            "TokenType": "JWT",
        }),
    )?;
    if status != 200 {
        let answer: Value = serde_json::from_str(&text).unwrap_or_default();
        bail!(
            "{}",
            xbox_reason(answer["XErr"].as_u64().unwrap_or(status.into()))
        );
    }
    let service: Xbox = parse(&text)?;
    let user_hash = service.display_claims["xui"][0]["uhs"]
        .as_str()
        .context("Xbox gave an unexpected answer")?;
    let (status, text) = post(
        "https://api.minecraftservices.com/authentication/login_with_xbox",
        &json!({ "identityToken": format!("XBL3.0 x={user_hash};{}", service.token) }),
    )?;
    match status {
        200 => {}
        403 => bail!(
            "Mojang has not accepted this application yet: Prism Launcher can be used \
                      meanwhile"
        ),
        _ => bail!("Minecraft did not accept the sign-in (error {status})"),
    }
    let minecraft: Minecraft = parse(&text)?;

    let authorization = format!("Bearer {}", minecraft.access_token);
    let get = |address: &str| {
        let headers = [("Authorization", authorization.as_str())];
        http::exchange("GET", &url(address), &headers, http::Body::Empty)
    };
    let (_, text) = get("https://api.minecraftservices.com/entitlements/mcstore")?;
    let owned: Value = serde_json::from_str(&text).unwrap_or_default();
    let is_game = |item: &Value| {
        let name = item["name"].as_str().unwrap_or_default();
        matches!(
            name,
            "game_minecraft"
                | "product_minecraft"
                | "product_game_pass_pc"
                | "product_game_pass_ultimate"
        )
    };
    if !owned["items"]
        .as_array()
        .is_some_and(|items| items.iter().any(is_game))
    {
        bail!("This account does not own Minecraft: Java Edition");
    }
    let (status, text) = get("https://api.minecraftservices.com/minecraft/profile")?;
    if status != 200 {
        bail!("This account has no player yet: open the official launcher once to choose a name");
    }
    let profile: Profile = parse(&text)?;

    // The old one stops working.
    Secret::MicrosoftSession.save(&tokens.refresh_token)?;
    paths::write(&path(), serde_json::to_string_pretty(&profile)?)?;
    let session = Session {
        profile,
        token: minecraft.access_token,
        expires: Instant::now() + Duration::from_secs(minecraft.expires_in.saturating_sub(600)),
    };
    *CURRENT.lock().unwrap() = Some(session.clone());
    Ok(session)
}
