//! The Fleet broker's board: the setting that names the broker, one read of `GET /v1/threads`,
//! and the state the app keeps from those reads.
//!
//! The reply is parsed once, here, into the broker's own wire types from `fleet_sched::core`.
//! What the app shows from them is in [`view`].

use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use fleet_sched::core::board::Board;
use reqwest::header::{AUTHORIZATION, HeaderValue};
use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::model::{Polled, Timed};

#[path = "broker_view.rs"]
pub mod view;

/// How many requests one read asks for.
pub const REQUESTS: u32 = 50;
/// A token file larger than this many bytes is refused.
pub const TOKEN_FILE_MAX: u64 = 64 * 1024;
/// A reply larger than this many bytes is refused.
pub const BOARD_MAX: usize = 8 * 1024 * 1024;
/// How long one request to the broker may take.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

/// The Fleet service's address: HTTPS, or HTTP to exactly `127.0.0.1` or `[::1]`, with no
/// username, password, query or fragment, and the path `/` once the URL is parsed.
/// [`BrokerAddress::parse`] is the only way to make one, including from a settings file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct BrokerAddress(url::Url);

/// Why an address was refused. None of the sentences repeats the address, so none of them shows
/// a password typed into it.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AddressError {
    #[error("The Fleet service address is not a URL: {0}.")]
    NotUrl(url::ParseError),
    #[error("The Fleet service address can't hold a username or password. Keep the token in the token file.")]
    Userinfo,
    #[error("The Fleet service address must use HTTPS, or HTTP to 127.0.0.1 or [::1].")]
    Transport,
    #[error("The Fleet service address can't have a path. Enter only its scheme, host and port.")]
    Path,
    #[error("The Fleet service address can't have a query.")]
    Query,
    #[error("The Fleet service address can't have a fragment.")]
    Fragment,
}

impl BrokerAddress {
    /// # Errors
    ///
    /// The first rule the trimmed address breaks, in the order of [`AddressError`]'s variants.
    pub fn parse(text: &str) -> Result<Self, AddressError> {
        let url = url::Url::parse(text.trim()).map_err(AddressError::NotUrl)?;
        if !url.username().is_empty() || url.password().is_some() {
            return Err(AddressError::Userinfo);
        }
        let loopback = match url.host() {
            Some(url::Host::Ipv4(ip)) => ip == std::net::Ipv4Addr::LOCALHOST,
            Some(url::Host::Ipv6(ip)) => ip == std::net::Ipv6Addr::LOCALHOST,
            Some(url::Host::Domain(_)) | None => false,
        };
        if !(url.scheme() == "https" || url.scheme() == "http" && loopback) {
            return Err(AddressError::Transport);
        }
        if url.path() != "/" {
            return Err(AddressError::Path);
        }
        if url.query().is_some() {
            return Err(AddressError::Query);
        }
        if url.fragment().is_some() {
            return Err(AddressError::Fragment);
        }
        Ok(Self(url))
    }

    /// The board's URL under this address.
    fn board(&self) -> url::Url {
        let mut url = self.0.clone();
        url.set_path("/v1/threads");
        url.set_query(Some(&format!("limit={REQUESTS}")));
        url
    }
}

impl std::fmt::Display for BrokerAddress {
    /// The scheme, host and port, without the trailing `/`.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0.as_str().trim_end_matches('/'))
    }
}

impl TryFrom<String> for BrokerAddress {
    type Error = AddressError;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        Self::parse(&text)
    }
}

impl From<BrokerAddress> for String {
    fn from(address: BrokerAddress) -> Self {
        address.to_string()
    }
}

/// The path of the file that holds the broker's bearer token, parsed when the setting is saved or
/// read from the settings file. The app stores this path and reads the file at each read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub enum TokenFile {
    /// An absolute path.
    Absolute(PathBuf),
    /// The part after `~/`: relative, with at least one name and no `..`.
    UnderHome(PathBuf),
}

impl TokenFile {
    /// # Errors
    ///
    /// A sentence when the trimmed path is empty, is neither absolute nor under `~/`, or names
    /// nothing inside the home folder after `~/`.
    pub fn parse(text: &str) -> Result<Self, String> {
        let path = text.trim();
        if path.is_empty() {
            return Err("Enter the path of the Fleet token file.".into());
        }
        if let Some(rest) = path.strip_prefix("~/") {
            let rest = Path::new(rest);
            let inside = rest
                .components()
                .all(|c| matches!(c, Component::Normal(_) | Component::CurDir))
                && rest.components().any(|c| matches!(c, Component::Normal(_)));
            return if inside {
                Ok(Self::UnderHome(rest.into()))
            } else {
                Err("The Fleet token file after ~/ must name a file inside your home folder, with no .. and no second /.".into())
            };
        }
        if !Path::new(path).is_absolute() {
            return Err("The Fleet token file must be an absolute path or start with ~/.".into());
        }
        Ok(Self::Absolute(path.into()))
    }

    fn resolve(&self) -> Result<PathBuf, ReadError> {
        self.resolve_in(std::env::var_os("HOME").as_deref())
    }

    /// The file's path when `HOME` is `home`. An absolute path needs no `HOME`. A path under `~/`
    /// needs an absolute `HOME`, and an empty or relative one counts as unset.
    pub(crate) fn resolve_in(&self, home: Option<&std::ffi::OsStr>) -> Result<PathBuf, ReadError> {
        match self {
            Self::Absolute(path) => Ok(path.clone()),
            Self::UnderHome(rest) => home
                .map(Path::new)
                .filter(|home| home.is_absolute())
                .map(|home| home.join(rest))
                .ok_or_else(|| ReadError::NoHome(self.clone())),
        }
    }
}

impl std::fmt::Display for TokenFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Absolute(path) => write!(f, "{}", path.display()),
            Self::UnderHome(rest) => write!(f, "~/{}", rest.display()),
        }
    }
}

impl TryFrom<String> for TokenFile {
    type Error = String;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        Self::parse(&text)
    }
}

impl From<TokenFile> for String {
    fn from(file: TokenFile) -> Self {
        file.to_string()
    }
}

/// Where the app reads the broker. It holds the token file's path, not the token.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS, schemars::JsonSchema)]
#[ts(export, rename = "FleetBrokerSetting")]
#[serde(rename_all = "camelCase")]
pub struct BrokerSetting {
    #[ts(type = "string")]
    #[schemars(with = "String")]
    pub address: BrokerAddress,
    #[ts(type = "string")]
    #[schemars(with = "String")]
    pub token_file: TokenFile,
}

impl BrokerSetting {
    /// Both blank is no setting.
    ///
    /// # Errors
    ///
    /// A sentence when only one is blank, or when either breaks its rule.
    pub fn parse(address: &str, token_file: &str) -> Result<Option<Self>, String> {
        match (address.trim().is_empty(), token_file.trim().is_empty()) {
            (true, true) => Ok(None),
            (false, false) => Ok(Some(Self {
                address: BrokerAddress::parse(address).map_err(|e| e.to_string())?,
                token_file: TokenFile::parse(token_file)?,
            })),
            (true, false) | (false, true) => Err("Enter both the Fleet service address and its token file.".into()),
        }
    }
}

/// Why one read found no board. Each sentence is built from this app's own facts (the setting, its
/// limits, and the system's error for the token file) and from at most three numbers taken from the
/// reply: the HTTP status code, and the line and column where the board parser stopped. No text of
/// the reply appears in any sentence.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ReadError {
    #[error("HOME is not set to an absolute folder, so the Fleet token file {0} can't be found.")]
    NoHome(TokenFile),
    #[error("The Fleet token file {0} doesn't exist.")]
    TokenMissing(TokenFile),
    #[error("Couldn't read the Fleet token file {0}: {1}.")]
    TokenUnreadable(TokenFile, String),
    #[error("The Fleet token file {0} is not a regular file.")]
    TokenNotFile(TokenFile),
    #[error("The Fleet token file {0} is larger than 64 KiB.")]
    TokenTooLarge(TokenFile),
    #[error("The earlier read of the Fleet token file {0} has not finished, so this read sent nothing.")]
    TokenReadPending(TokenFile),
    #[error("The Fleet token file {0} holds no token once the white space around it is removed.")]
    TokenEmpty(TokenFile),
    #[error("The Fleet token file {0} is not valid UTF-8 text.")]
    TokenNotText(TokenFile),
    #[error("The Fleet token file {0} holds a character an HTTP header can't carry, such as a line break.")]
    TokenNotHeader(TokenFile),
    /// The request's time ran out before the status and headers were read.
    #[error("The reply headers from the Fleet service at {0} didn't arrive within {secs} seconds.", secs = REQUEST_TIMEOUT.as_secs())]
    Timeout(BrokerAddress),
    /// The status and headers were read, and the request's time ran out in the body.
    #[error("The reply from the Fleet service at {0} didn't finish within {secs} seconds.", secs = REQUEST_TIMEOUT.as_secs())]
    BodyTimeout(BrokerAddress),
    #[error("Couldn't connect to the Fleet service at {0}.")]
    Connect(BrokerAddress),
    /// The request failed before a status and headers were read: the connection closed first, or
    /// the headers did not parse.
    #[error("Couldn't read a reply from the Fleet service at {0}.")]
    NoReply(BrokerAddress),
    /// The status and headers were read, and the body then failed: it stopped short or did not
    /// decode.
    #[error("Couldn't read the whole reply from the Fleet service at {0}.")]
    BodyFailed(BrokerAddress),
    #[error("The Fleet service answered HTTP {0}.")]
    Status(u16),
    #[error("The Fleet service answered HTTP {0} with an empty reply.")]
    Empty(u16),
    #[error("The Fleet service sent a reply this app can't read as a board (line {line}, column {column}).")]
    Unreadable { line: usize, column: usize },
    /// The `Content-Length` header is over the limit, so no body was read.
    #[error("The Fleet service's reply says it is larger than 8 MiB, so this app didn't read its body.")]
    SaysTooLarge,
    /// More than the limit arrived.
    #[error("The Fleet service sent a reply larger than 8 MiB.")]
    ReplyTooLarge,
}

impl ReadError {
    /// The reason for the log. It may hold the address, the HTTP status code and the parser
    /// position, and nothing else from the setting: no token file path and no system error text.
    pub fn for_log(&self) -> String {
        match self {
            Self::NoHome(_) => "HOME is not set to an absolute folder.".into(),
            Self::TokenMissing(_) => "The token file doesn't exist.".into(),
            Self::TokenUnreadable(..) => "The token file couldn't be read.".into(),
            Self::TokenNotFile(_) => "The token file is not a regular file.".into(),
            Self::TokenTooLarge(_) => "The token file is larger than 64 KiB.".into(),
            Self::TokenReadPending(_) => "An earlier token file read has not finished.".into(),
            Self::TokenEmpty(_) => "The token file holds no token.".into(),
            Self::TokenNotText(_) => "The token file is not valid UTF-8 text.".into(),
            Self::TokenNotHeader(_) => "The token file holds a character an HTTP header can't carry.".into(),
            Self::Timeout(_)
            | Self::BodyTimeout(_)
            | Self::Connect(_)
            | Self::NoReply(_)
            | Self::BodyFailed(_)
            | Self::Status(_)
            | Self::Empty(_)
            | Self::Unreadable { .. }
            | Self::SaysTooLarge
            | Self::ReplyTooLarge => self.to_string(),
        }
    }
}

/// The client for broker reads. It follows no redirect and uses no proxy, so the one request a
/// read sends goes to the setting's address.
///
/// # Errors
///
/// A sentence when the HTTP client can't start.
pub fn client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .timeout(REQUEST_TIMEOUT)
        .build()
        .map_err(|e| format!("Couldn't start the Fleet service client: {e}"))
}

/// The bearer header from the token file. It reads the file and sends nothing. A
/// path that is not a regular file, such as a directory or a named pipe, is refused before it is
/// opened.
fn authorization(file: &TokenFile) -> Result<HeaderValue, ReadError> {
    let path = file.resolve()?;
    let io = |e: std::io::Error| match e.kind() {
        std::io::ErrorKind::NotFound => ReadError::TokenMissing(file.clone()),
        _ => ReadError::TokenUnreadable(file.clone(), e.to_string()),
    };
    let metadata = std::fs::metadata(&path).map_err(io)?;
    if !metadata.is_file() {
        return Err(ReadError::TokenNotFile(file.clone()));
    }
    if metadata.len() > TOKEN_FILE_MAX {
        return Err(ReadError::TokenTooLarge(file.clone()));
    }
    // Reads at most one byte past the limit.
    let mut bytes = Vec::new();
    std::io::Read::read_to_end(
        &mut std::io::Read::take(std::fs::File::open(&path).map_err(io)?, TOKEN_FILE_MAX + 1),
        &mut bytes,
    )
    .map_err(io)?;
    if bytes.len() as u64 > TOKEN_FILE_MAX {
        return Err(ReadError::TokenTooLarge(file.clone()));
    }
    // The broker's rule: the file as UTF-8, without the white space `str::trim` removes.
    let text = std::str::from_utf8(&bytes).map_err(|_| ReadError::TokenNotText(file.clone()))?;
    let token = text.trim();
    if token.is_empty() {
        return Err(ReadError::TokenEmpty(file.clone()));
    }
    let mut value =
        HeaderValue::from_str(&format!("Bearer {token}")).map_err(|_| ReadError::TokenNotHeader(file.clone()))?;
    value.set_sensitive(true);
    Ok(value)
}

/// Reads the token file on a blocking thread.
#[derive(Clone, Default)]
pub struct TokenReader {
    /// Runs on the blocking thread before each read, so a test can hold a read.
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) before_read: Option<Arc<dyn Fn() + Send + Sync>>,
}

/// Marks the token read finished when dropped.
struct Done(Arc<AtomicBool>);

impl Drop for Done {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

impl std::fmt::Debug for TokenReader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TokenReader").finish_non_exhaustive()
    }
}

impl TokenReader {
    /// While a read under the same `reading` flag has not returned, submits nothing.
    async fn read(&self, file: &TokenFile, reading: &Arc<AtomicBool>) -> Result<HeaderValue, ReadError> {
        if reading.swap(true, Ordering::SeqCst) {
            return Err(ReadError::TokenReadPending(file.clone()));
        }
        // Clears the flag when the blocking job ends.
        let done = Done(reading.clone());
        let owned = file.clone();
        #[cfg(any(test, feature = "test-support"))]
        let before_read = self.before_read.clone();
        tokio::task::spawn_blocking(move || {
            let _done = done;
            #[cfg(any(test, feature = "test-support"))]
            if let Some(hook) = before_read {
                hook();
            }
            authorization(&owned)
        })
        .await
        .map_err(|e| ReadError::TokenUnreadable(file.clone(), e.to_string()))?
    }
}

/// Reads the board once with a client from [`client`]. A token-file error sends no request. The
/// token file is read on a blocking thread. When `current` is false after the token is read, the
/// read sends nothing and returns `None`.
///
/// # Errors
///
/// [`ReadError`] for the first step that failed.
pub async fn read_board(
    http: &reqwest::Client,
    tokens: &TokenReader,
    setting: &BrokerSetting,
    reading: &Arc<AtomicBool>,
    current: impl Fn() -> bool,
) -> Result<Option<Board>, ReadError> {
    let authorization = tokens.read(&setting.token_file, reading).await?;
    if !current() {
        return Ok(None);
    }
    let address = &setting.address;
    // The client's timeout counts from the start of the request, so a timeout in the body means
    // the whole reply didn't finish in that time.
    let transport = |timeout: fn(BrokerAddress) -> ReadError, otherwise: fn(BrokerAddress) -> ReadError| {
        move |e: reqwest::Error| {
            if e.is_timeout() {
                timeout(address.clone())
            } else if e.is_connect() {
                ReadError::Connect(address.clone())
            } else {
                otherwise(address.clone())
            }
        }
    };
    let response = http
        .get(address.board())
        .header(AUTHORIZATION, authorization)
        .send()
        .await
        .map_err(transport(ReadError::Timeout, ReadError::NoReply))?;
    let status = response.status();
    if !status.is_success() {
        return Err(ReadError::Status(status.as_u16()));
    }
    if response
        .content_length()
        .is_some_and(|length| length > BOARD_MAX as u64)
    {
        return Err(ReadError::SaysTooLarge);
    }
    let mut response = response;
    let mut body = Vec::new();
    while let Some(piece) = response
        .chunk()
        .await
        .map_err(transport(ReadError::BodyTimeout, ReadError::BodyFailed))?
    {
        if body.len() + piece.len() > BOARD_MAX {
            return Err(ReadError::ReplyTooLarge);
        }
        body.extend_from_slice(&piece);
    }
    if body.is_empty() {
        return Err(ReadError::Empty(status.as_u16()));
    }
    // The parse runs on a blocking thread.
    tokio::task::spawn_blocking(move || {
        serde_json::from_slice(&body).map_err(|e| ReadError::Unreadable {
            line: e.line(),
            column: e.column(),
        })
    })
    .await
    .unwrap_or_else(|e| std::panic::resume_unwind(e.into_panic()))
    .map(Some)
}

/// Counts saves of the setting. A read lands only under the revision it started in.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Revision(u64);

/// The broker setting and what its reads found, kept together so a board is never paired with
/// another setting's address.
#[derive(Debug, Clone, Default)]
pub enum BrokerState {
    #[default]
    NotConfigured,
    /// No read has finished yet under this setting.
    Checking(BrokerSetting),
    Configured {
        setting: BrokerSetting,
        board: Box<Polled<Board>>,
    },
}

/// The state and the revision of the setting it belongs to.
#[derive(Debug, Clone, Default)]
pub struct BrokerReads {
    revision: Revision,
    /// Set while a token read under this setting has not returned. Each save makes a new one.
    reading: Arc<AtomicBool>,
    state: BrokerState,
}

impl BrokerReads {
    pub fn new(setting: Option<BrokerSetting>) -> Self {
        Self {
            revision: Revision::default(),
            reading: Arc::default(),
            state: setting.map_or(BrokerState::NotConfigured, BrokerState::Checking),
        }
    }

    pub fn state(&self) -> &BrokerState {
        &self.state
    }

    /// Replaces the setting. The board read under the old one goes in the same step, and no
    /// read started before this lands.
    pub fn save(&mut self, setting: Option<BrokerSetting>) {
        *self = Self {
            revision: Revision(self.revision.0.wrapping_add(1)),
            ..Self::new(setting)
        };
    }

    /// The setting to read now, the revision the read must land under, and the setting's flag
    /// for a token read that has not returned.
    pub fn next_read(&self) -> Option<(Revision, BrokerSetting, Arc<AtomicBool>)> {
        match &self.state {
            BrokerState::NotConfigured => None,
            BrokerState::Checking(setting) | BrokerState::Configured { setting, .. } => {
                Some((self.revision, setting.clone(), self.reading.clone()))
            }
        }
    }

    /// Whether the setting has not been saved since `revision`.
    pub fn is_current(&self, revision: Revision) -> bool {
        self.revision == revision
    }

    /// Records a finished read if the setting has not been saved since it started. Returns
    /// whether it landed.
    pub fn land(&mut self, revision: Revision, result: Result<Timed<Board>, Timed<String>>) -> bool {
        if revision != self.revision {
            return false;
        }
        self.state = match std::mem::take(&mut self.state) {
            BrokerState::NotConfigured => return false,
            BrokerState::Checking(setting) => {
                let mut board = Box::new(Polled::default());
                board.record(result);
                BrokerState::Configured { setting, board }
            }
            BrokerState::Configured { setting, mut board } => {
                board.record(result);
                BrokerState::Configured { setting, board }
            }
        };
        true
    }
}

#[cfg(test)]
#[path = "broker_tests.rs"]
mod tests;
