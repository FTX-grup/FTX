//! Ely.by sessions. Secrets never implement Debug; persisted tokens are user-bound DPAPI blobs.
use crate::progress::Progress;
use anyhow::{Context, Result, anyhow, bail};
use md5::{Digest, Md5};
use reqwest::{blocking::Client, redirect::Policy};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::Sha256;
use std::{
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    time::Duration,
};
use uuid::Uuid;

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ElySession {
    pub username: String,
    pub uuid: String,
    access_token: String,
    client_token: String,
}

impl ElySession {
    pub fn nickname(&self) -> &str {
        &self.username
    }
    pub(crate) fn access_token(&self) -> &str {
        &self.access_token
    }
}

#[derive(Debug)]
pub struct SessionExpired;
impl std::fmt::Display for SessionExpired {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Ely.by session expired. Sign in again.")
    }
}
impl std::error::Error for SessionExpired {}

#[derive(Debug)]
pub struct TwoFactorRequired;
impl std::fmt::Display for TwoFactorRequired {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Enter a fresh six-digit Ely.by authenticator code.")
    }
}
impl std::error::Error for TwoFactorRequired {}

/// Do not expose raw HTTP bodies or tokens through authentication diagnostics.
#[derive(Debug, Clone, Copy)]
pub(crate) enum LoginFailure {
    Credentials,
    Timeout,
    Network,
    RateLimited,
    Service,
}
impl std::fmt::Display for LoginFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Credentials => "Ely.by rejected the sign-in",
            Self::Timeout => "Ely.by request timed out",
            Self::Network => "Cannot connect to Ely.by",
            Self::RateLimited => "Too many Ely.by requests. Try later",
            Self::Service => "Ely.by service is unavailable",
        })
    }
}
impl std::error::Error for LoginFailure {}

fn valid_token(s: &str) -> bool {
    !s.is_empty() && s.len() <= 8192 && s.chars().all(|c| !c.is_whitespace() && !c.is_control())
}

fn session_from(data: &Value, client: &str) -> Result<ElySession> {
    let profile = data
        .get("selectedProfile")
        .ok_or_else(|| anyhow!("Ely.by profile missing"))?;
    let name = profile["name"]
        .as_str()
        .filter(|s| valid_token(s))
        .ok_or_else(|| anyhow!("Invalid Ely.by player name"))?;
    let access = data["accessToken"]
        .as_str()
        .filter(|s| valid_token(s))
        .ok_or_else(|| anyhow!("Invalid Ely.by session"))?;
    if data["clientToken"].as_str() != Some(client) || !valid_token(client) {
        bail!("Ely.by client token mismatch");
    }
    let id = profile["id"]
        .as_str()
        .and_then(|v| Uuid::parse_str(v).ok())
        .ok_or_else(|| anyhow!("Invalid Ely.by profile ID"))?;
    Ok(ElySession {
        username: name.to_owned(),
        uuid: id.simple().to_string(),
        access_token: access.to_owned(),
        client_token: client.to_owned(),
    })
}

fn post(action: &str, payload: Value, with_code: bool) -> Result<Value> {
    let client = Client::builder()
        .timeout(Duration::from_secs(20))
        .connect_timeout(Duration::from_secs(5))
        .redirect(Policy::none())
        .build()
        .map_err(|_| anyhow!("Cannot initialize Ely.by connection"))?;
    let response = client
        .post(format!("https://authserver.ely.by/auth/{action}"))
        .header("User-Agent", crate::USER_AGENT)
        .json(&payload)
        .send()
        .map_err(|e| {
            if e.is_timeout() {
                LoginFailure::Timeout
            } else {
                LoginFailure::Network
            }
        })?;
    let status = response.status().as_u16();
    if status == 429 {
        return Err(LoginFailure::RateLimited.into());
    }
    if !matches!(status, 200 | 204 | 400 | 401 | 403) {
        return Err(LoginFailure::Service.into());
    }
    // Response bodies may contain credentials; never include raw bodies in diagnostics.
    let mut bytes = Vec::new();
    let read = response.take(256 * 1024 + 1).read_to_end(&mut bytes);
    if read.is_err() || bytes.len() > 256 * 1024 {
        bytes.fill(0);
        bail!("Invalid Ely.by response");
    }
    decode_response(action, status, with_code, &mut bytes)
}

fn decode_response(action: &str, status: u16, with_code: bool, bytes: &mut [u8]) -> Result<Value> {
    if action == "invalidate"
        && matches!(status, 200 | 204)
        && bytes.iter().all(|b| b.is_ascii_whitespace())
    {
        return Ok(json!({}));
    }
    let parsed = serde_json::from_slice::<Value>(bytes);
    bytes.fill(0);
    let data = parsed.map_err(|_| anyhow!("Invalid Ely.by response"))?;
    if !data.is_object() {
        bail!("Invalid Ely.by response");
    }
    if status == 200
        && data
            .get("error")
            .is_none_or(|e| e.is_null() || e.as_str() == Some(""))
    {
        return Ok(data);
    }
    if action == "refresh" {
        return Err(SessionExpired.into());
    }
    if action == "authenticate" {
        if data["errorMessage"] == "Account protected with two factor auth."
            || (with_code && status == 401)
        {
            return Err(TwoFactorRequired.into());
        }
        return Err(LoginFailure::Credentials.into());
    }
    bail!("Ely.by sign-out failed")
}

pub fn authenticate(username: &str, password: &str, totp: Option<&str>) -> Result<ElySession> {
    let username = username.trim();
    let code = totp.unwrap_or("").trim();
    if username.is_empty() || password.is_empty() {
        bail!("Enter Ely.by login and password");
    }
    if !code.is_empty() && (code.len() != 6 || !code.bytes().all(|c| c.is_ascii_digit())) {
        return Err(TwoFactorRequired.into());
    }
    let client_token = Uuid::new_v4().to_string();
    let password = if code.is_empty() {
        password.to_owned()
    } else {
        format!("{password}:{code}")
    };
    let response = post(
        "authenticate",
        json!({"username": username, "password": password, "clientToken": client_token}),
        !code.is_empty(),
    )?;
    session_from(&response, &client_token)
}

pub fn refresh(session: &ElySession) -> Result<ElySession> {
    let data = post(
        "refresh",
        json!({"accessToken": session.access_token, "clientToken": session.client_token}),
        false,
    )?;
    let updated = session_from(&data, &session.client_token)?;
    if updated.uuid != session.uuid {
        return Err(SessionExpired.into());
    }
    Ok(updated)
}

pub fn invalidate(session: &ElySession) -> Result<()> {
    post(
        "invalidate",
        json!({"accessToken": session.access_token, "clientToken": session.client_token}),
        false,
    )?;
    Ok(())
}

pub fn offline_uuid(nickname: &str) -> String {
    let mut bytes: [u8; 16] = Md5::digest(format!("OfflinePlayer:{nickname}").as_bytes()).into();
    bytes[6] = (bytes[6] & 0x0f) | 0x30;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    Uuid::from_bytes(bytes).to_string()
}

fn session_path(root: &Path) -> PathBuf {
    root.join("config").join("ely-session.dat")
}

#[cfg(windows)]
fn dpapi(data: &[u8], encrypt: bool) -> Result<Vec<u8>> {
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{
        CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
    };
    let src = CRYPT_INTEGER_BLOB {
        cbData: u32::try_from(data.len())?,
        pbData: data.as_ptr() as *mut u8,
    };
    let mut out = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: null_mut(),
    };
    // Default DPAPI scope is the signed-in Windows user, not the machine.
    let okay = unsafe {
        if encrypt {
            CryptProtectData(
                &src,
                null(),
                null(),
                null(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
        } else {
            CryptUnprotectData(
                &src,
                null_mut(),
                null(),
                null(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
        }
    };
    if okay == 0 || out.pbData.is_null() {
        bail!("Windows could not protect or restore this session");
    }
    let result = unsafe {
        let result = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
        std::ptr::write_bytes(out.pbData, 0, out.cbData as usize);
        LocalFree(out.pbData.cast());
        result
    };
    Ok(result)
}

#[cfg(not(windows))]
fn dpapi(_: &[u8], _: bool) -> Result<Vec<u8>> {
    bail!("Remembering sessions requires Windows user-bound storage")
}

pub fn load_session(root: &Path) -> Result<Option<ElySession>> {
    let path = session_path(root);
    let mut file = match fs::File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => bail!("Could not read saved Ely.by session"),
    };
    let mut bytes = Vec::new();
    Read::by_ref(&mut file)
        .take(64 * 1024 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| anyhow!("Could not read saved Ely.by session"))?;
    if bytes.len() > 64 * 1024 {
        bail!("Invalid saved Ely.by session");
    }
    let mut secret = dpapi(&bytes, false)?;
    let parsed = serde_json::from_slice::<ElySession>(&secret);
    secret.fill(0);
    let session = parsed.map_err(|_| anyhow!("Invalid saved Ely.by session"))?;
    if !valid_token(&session.username)
        || !valid_token(&session.access_token)
        || !valid_token(&session.client_token)
        || Uuid::parse_str(&session.uuid).is_err()
    {
        bail!("Invalid saved Ely.by session");
    }
    Ok(Some(session))
}

fn replace_file(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| anyhow!("Invalid storage path"))?;
    fs::create_dir_all(parent)?;
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    file.write_all(bytes)?;
    file.as_file().sync_all()?;
    file.persist(path).map_err(|e| e.error)?;
    Ok(())
}

pub fn save_session(root: &Path, session: &ElySession) -> Result<()> {
    let mut bytes = serde_json::to_vec(session).map_err(|_| anyhow!("Could not encode session"))?;
    let encrypted = dpapi(&bytes, true);
    bytes.fill(0);
    replace_file(&session_path(root), &encrypted?).context("Could not save Ely.by session")
}

pub fn clear_session(root: &Path) -> Result<()> {
    match fs::remove_file(session_path(root)) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(_) => bail!("Could not clear saved Ely.by session"),
    }
}

const AGENT_VERSION: &str = "1.2.8";
const AGENT_NAME: &str = "authlib-injector-1.2.8.jar";
const AGENT_SIZE: usize = 349681;
const AGENT_SHA256: &str = "9c7f4343e6c82034958ffb48c14a2cb0c85928be7283103ce17da00c6d5a7b10";

fn agent_verified(bytes: &[u8]) -> bool {
    bytes.len() == AGENT_SIZE
        && Sha256::digest(bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
            == AGENT_SHA256
}

fn agent_target(root: &Path) -> PathBuf {
    root.join("libraries")
        .join("moe")
        .join("yushi")
        .join("authlib-injector")
        .join(AGENT_VERSION)
        .join(AGENT_NAME)
}

/// Only a genuinely missing auth library may be installed. Its pinned SHA-256
/// is checked independently of the transfer helper's size/path validation.
fn agent_present(path: &Path) -> Result<bool> {
    let spec = crate::backend::DownloadSpec {
        size: Some(AGENT_SIZE as u64),
        ..Default::default()
    };
    if !crate::backend::ensure_missing_or_valid(path, &spec).with_context(|| {
        format!("Automatic repair is disabled; Existing Ely.by auth library is invalid; FTX left it unchanged. Back up or move it manually: {}", path.display())
    })? {
        return Ok(false);
    }
    let mut bytes = Vec::new();
    fs::File::open(path)?
        .take(AGENT_SIZE as u64 + 1)
        .read_to_end(&mut bytes)?;
    if !agent_verified(&bytes) {
        bail!(
            "Automatic repair is disabled; Existing Ely.by auth library checksum differs; FTX left it unchanged. Back up or move it manually: {}",
            path.display()
        );
    }
    Ok(true)
}

pub(crate) fn ensure_agent(root: &Path, progress: &Progress) -> Result<PathBuf> {
    let target = agent_target(root);
    progress.check()?;
    if agent_present(&target)? {
        return Ok(target);
    }

    progress.status("Preparing Ely.by auth library");
    let client = Client::builder()
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(30))
        .redirect(Policy::custom(|a| {
            if a.url().scheme() != "https" || a.previous().len() >= 8 {
                a.error("Unsafe redirect")
            } else {
                a.follow()
            }
        }))
        .build()
        .map_err(|_| anyhow!("Could not initialize auth library download"))?;
    let url = format!(
        "https://github.com/yushijinhun/authlib-injector/releases/download/v{AGENT_VERSION}/{AGENT_NAME}"
    );
    let response = client
        .get(url)
        .header("User-Agent", crate::USER_AGENT)
        .send()
        .and_then(|response| response.error_for_status())
        .map_err(|_| anyhow!("Could not download Ely.by auth library"))?;
    let mut bytes = Vec::new();
    response
        .take(AGENT_SIZE as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| anyhow!("Auth library download failed"))?;
    if !agent_verified(&bytes) {
        bail!("Auth library integrity verification failed");
    }
    progress.check()?;
    crate::backend::atomic_write_missing(&target, &bytes)?;
    if !agent_present(&target)? {
        bail!("Auth library disappeared during preparation");
    }
    Ok(target)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn java_offline_uuid_matches() {
        assert_eq!(
            offline_uuid("Player"),
            "a01e3843-e521-3998-958a-f459800e4d11"
        );
    }

    #[test]
    fn remote_credentials_and_bodies_are_never_echoed_in_errors() {
        for (action, status, body) in [
            (
                "authenticate",
                401,
                r#"{"error":"synthetic-password","errorMessage":"synthetic-token"}"#,
            ),
            ("refresh", 403, r#"{"error":"synthetic-token"}"#),
            ("invalidate", 400, r#"{"error":"synthetic-client"}"#),
            ("authenticate", 200, r#"{"invalid":"synthetic-token"#),
            ("refresh", 200, r#""synthetic-token""#),
        ] {
            let mut raw = body.as_bytes().to_vec();
            let error = decode_response(action, status, false, &mut raw).unwrap_err();
            assert!(!format!("{error:#} {error:?}").contains("synthetic-"));
            assert!(raw.iter().all(|b| *b == 0));
        }
        let mut totp = br#"{"errorMessage":"Account protected with two factor auth."}"#.to_vec();
        let error = decode_response("authenticate", 401, false, &mut totp).unwrap_err();
        assert!(error.is::<TwoFactorRequired>());
        let mut refresh = br#"{"accessToken":"synthetic-access"}"#.to_vec();
        assert_eq!(
            decode_response("refresh", 200, false, &mut refresh).unwrap()["accessToken"],
            "synthetic-access"
        );
    }

    #[test]
    fn response_requires_correct_client_and_uuid() {
        let fixture = json!({"selectedProfile": {"name":"Test", "id":"a01e3843e5213998958af459800e4d11"}, "accessToken":"synthetic-token","clientToken":"test-client"});
        let session = session_from(&fixture, "test-client").unwrap();
        assert_eq!(session.nickname(), "Test");
        assert_eq!(session.uuid, "a01e3843e5213998958af459800e4d11");
        assert!(session_from(&fixture, "different").is_err());
        assert!(session_from(&json!({"selectedProfile":{"id":"bad","name":"Test"},"accessToken":"token","clientToken":"test-client"}), "test-client").is_err());
    }

    #[test]
    #[cfg(windows)]
    fn dpapi_roundtrip_uses_only_synthetic_credentials() {
        let temp = tempfile::tempdir().unwrap();
        assert!(load_session(temp.path()).unwrap().is_none());
        let session = ElySession {
            username: "Test".into(),
            uuid: "a01e3843e5213998958af459800e4d11".into(),
            access_token: "synthetic-secret".into(),
            client_token: "synthetic-client".into(),
        };
        save_session(temp.path(), &session).unwrap();
        let raw = fs::read(session_path(temp.path())).unwrap();
        assert!(
            !raw.windows(b"synthetic-secret".len())
                .any(|v| v == b"synthetic-secret")
        );
        let actual = load_session(temp.path()).unwrap().unwrap();
        assert!(actual.access_token == session.access_token);
        clear_session(temp.path()).unwrap();
        assert!(load_session(temp.path()).unwrap().is_none());
    }

    #[test]
    fn existing_auth_library_checksum_mismatch_is_not_overwritten() {
        let temp = tempfile::tempdir().unwrap();
        let target = agent_target(temp.path());
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        let existing = vec![0xA5; AGENT_SIZE];
        fs::write(&target, &existing).unwrap();
        let error = ensure_agent(temp.path(), &Progress::new())
            .expect_err("modified auth library must not be repaired");
        assert!(
            error
                .to_string()
                .starts_with("Automatic repair is disabled;")
        );
        assert_eq!(fs::read(target).unwrap(), existing);
    }
}
