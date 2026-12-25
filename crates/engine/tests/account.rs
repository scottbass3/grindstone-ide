//! Signing in, against a server that answers like Microsoft, Xbox and Minecraft.
//! Everything is in one test: the account of a computer is shared by the whole program.
#![cfg(debug_assertions)]

use std::{
    fs,
    io::{BufRead as _, BufReader, Read as _, Write as _},
    net::TcpListener,
    sync::{Arc, Mutex, atomic::AtomicBool},
};

use grindstone_engine::{account, launcher::Launcher, secrets::Secret};

/// Answers of the server that a test can change, by path.
type Answers = Arc<Mutex<Vec<(&'static str, Vec<(u16, String)>)>>>;

fn serve(answers: Answers, received: Arc<Mutex<Vec<String>>>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let (mut head, mut length) = (String::new(), 0);
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap() <= 2 {
                    break;
                }
                if let Some(size) = line.to_lowercase().strip_prefix("content-length:") {
                    length = size.trim().parse().unwrap();
                }
                head += &line;
            }
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            let path = head.split(' ').nth(1).unwrap().to_owned();
            let mut answers = answers.lock().unwrap();
            let known = answers.iter_mut().find(|(end, _)| path.ends_with(end));
            let (status, text) = match known {
                // The last one stays.
                Some((_, list)) if list.len() > 1 => list.remove(0),
                Some((_, list)) => list[0].clone(),
                None => (404, String::new()),
            };
            let body = String::from_utf8_lossy(&body).into_owned();
            received.lock().unwrap().push(format!("{head}\n{body}"));
            write!(
                stream,
                "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}",
                text.len()
            )
            .unwrap();
        }
    });
    address
}

#[test]
fn an_account_signs_in_and_stays() {
    let home = tempfile::tempdir().unwrap();
    let ok = |text: &str| vec![(200, text.to_owned())];
    let answers: Answers = Arc::new(Mutex::new(vec![
        (
            "/devicecode",
            ok(
                r#"{"user_code": "ABCD", "verification_uri": "https://example.com/link",
                "device_code": "secret-device", "expires_in": 60, "interval": 1}"#,
            ),
        ),
        (
            "/token",
            vec![
                (400, r#"{"error": "authorization_pending"}"#.into()),
                (
                    200,
                    r#"{"access_token": "ms-1", "refresh_token": "refresh-1"}"#.into(),
                ),
            ],
        ),
        ("/user/authenticate", ok(r#"{"Token": "xbox"}"#)),
        (
            "/xsts/authorize",
            ok(r#"{"Token": "xsts", "DisplayClaims": {"xui": [{"uhs": "hash"}]}}"#),
        ),
        (
            "/login_with_xbox",
            ok(r#"{"access_token": "game-token", "expires_in": 600}"#),
        ),
        (
            "/entitlements/mcstore",
            ok(r#"{"items": [{"name": "game_minecraft"}]}"#),
        ),
        (
            "/minecraft/profile",
            ok(r#"{"id": "0123456789abcdef0123456789abcdef", "name": "Someone"}"#),
        ),
    ]));
    let set = |path: &str, status: u16, text: &str| {
        let mut answers = answers.lock().unwrap();
        let known = answers.iter_mut().find(|(known, _)| *known == path);
        known.unwrap().1 = vec![(status, text.to_owned())];
    };
    let received = Arc::new(Mutex::new(Vec::new()));
    let address = serve(answers.clone(), received.clone());
    unsafe {
        std::env::set_var("GRINDSTONE_HOME", home.path().join("data"));
        std::env::set_var("GRINDSTONE_KEYCHAIN", home.path().join("keychain"));
        std::env::remove_var("GRINDSTONE_MICROSOFT_CLIENT");
    }
    // Without the number of an application, nothing is asked.
    if account::client().is_none() {
        let error = account::invite().err().unwrap().to_string();
        assert!(error.contains("cannot sign in yet"), "{error}");
    }
    unsafe {
        std::env::set_var("GRINDSTONE_MICROSOFT_CLIENT", "test-client");
        std::env::set_var("GRINDSTONE_ACCOUNTS", &address);
    }
    let offline = ["--offline".to_owned(), "Someone".to_owned()];
    let launcher = Launcher::own().unwrap();
    let error = launcher.launch("a", &offline).err().unwrap().to_string();
    assert!(error.contains("Sign in once"), "{error}");

    let go = AtomicBool::new(false);
    let invitation = account::invite().unwrap();
    assert_eq!(invitation.user_code, "ABCD");
    let profile = account::wait(&invitation, &go).unwrap();
    assert_eq!(profile.name, "Someone");
    assert_eq!(account::current(), Some(profile));
    assert_eq!(account::session().unwrap().token, "game-token");
    assert_eq!(Secret::MicrosoftSession.read().unwrap(), "refresh-1");
    // Only the keychain knows a secret.
    let kept = fs::read_to_string(home.path().join("data/account.json")).unwrap();
    assert!(!kept.contains("refresh-1") && !kept.contains("game-token"));
    {
        let received = received.lock().unwrap();
        let has = |text: &str| received.iter().any(|request| request.contains(text));
        assert!(has("d=ms-1") && has("XBL3.0 x=hash;xsts") && has("Bearer game-token"));
    }

    // The session of 600 s is renewed 600 s before its end: at once.
    set(
        "/token",
        200,
        r#"{"access_token": "ms-2", "refresh_token": "refresh-2"}"#,
    );
    account::session().unwrap();
    assert_eq!(Secret::MicrosoftSession.read().unwrap(), "refresh-2");

    let error = || format!("{:#}", account::session().unwrap_err());
    set("/xsts/authorize", 401, r#"{"XErr": 2148916233}"#);
    assert!(error().contains("no Xbox profile"));
    set(
        "/xsts/authorize",
        200,
        r#"{"Token": "xsts", "DisplayClaims": {"xui": [{"uhs": "hash"}]}}"#,
    );
    set("/login_with_xbox", 403, "");
    assert!(error().contains("has not accepted this application"));
    set(
        "/login_with_xbox",
        200,
        r#"{"access_token": "game-token", "expires_in": 600}"#,
    );
    set("/entitlements/mcstore", 200, r#"{"items": []}"#);
    assert!(error().contains("does not own Minecraft"));
    set("/token", 400, r#"{"error": "invalid_grant"}"#);
    assert!(error().contains("sign in again"));

    account::sign_out().unwrap();
    assert_eq!(account::current(), None);
    assert!(Secret::MicrosoftSession.read().is_none());
}
