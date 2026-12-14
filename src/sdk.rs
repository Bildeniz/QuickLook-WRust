//! The native plugin contract shared by the host and worker executables.

mod content;
mod manifest;
mod wire;

use std::{error::Error, fmt};

use serde::{Deserialize, Serialize};

use crate::controller::RequestId;

pub use content::{
    Action, Content, Document, Field, MAX_DISPLAY_BYTES, NavigationTarget, Presentation, Severity,
    TextRole, TextSpan, TreeNode,
};
pub use manifest::{
    Architecture, Capability, EntryPoint, EntryPoints, MANIFEST_SCHEMA_VERSION, MAX_MANIFEST_BYTES,
    Manifest,
};
pub use wire::{
    decode_action_reply, decode_cancelled_response, decode_request, decode_request_for,
    decode_response, encode_action_reply, encode_cancelled_request, encode_cancelled_response,
    encode_failure, encode_request, encode_response, encode_response_for,
};

pub const HOST_ID: &str = "quicklook-wrust";
pub const MAX_INPUT_PREFIX: usize = 64 * 1024;
pub const MAX_FRAME_BYTES: usize = 512 * 1024;
pub const MAX_WIRE_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_ASSET_BYTES: usize = 256 * 1024;
pub const MAX_ASSET_CHUNK: usize = 16 * 1024;
pub const SUPPORTED: VersionRange = VersionRange {
    major: 1,
    min_minor: 0,
    max_minor: 0,
};

pub type Nonce = [u8; 16];

/// Result of a user-approved action on a specific preview generation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActionReply {
    pub request: RequestId,
    pub action: Action,
    pub status: ActionStatus,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActionStatus {
    Applied,
    Unavailable,
    Stale,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AbiVersion {
    pub major: u16,
    pub minor: u16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VersionRange {
    pub major: u16,
    pub min_minor: u16,
    pub max_minor: u16,
}

impl VersionRange {
    pub fn negotiate(self, other: Self) -> Result<AbiVersion, ProtocolError> {
        let lower = self.min_minor.max(other.min_minor);
        let upper = self.max_minor.min(other.max_minor);
        if self.major == 0 || self.major != other.major || lower > upper {
            return Err(ProtocolError::Version);
        }
        Ok(AbiVersion {
            major: self.major,
            minor: upper,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Input {
    pub name: String,
    pub extension: Option<String>,
    pub size: Option<u64>,
    pub prefix: Vec<u8>,
    pub assets: Vec<Asset>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Asset {
    pub id: String,
    pub media_type: String,
    pub bytes: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    pub request: RequestId,
    pub nonce: Nonce,
    pub abi: AbiVersion,
    pub input: Input,
    pub capabilities: Vec<Capability>,
    pub cancelled: bool,
    plugin_id: String,
    plugin_version: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Response {
    pub document: Document,
    pub progress: Vec<Progress>,
    pub partials: Vec<Document>,
    pub assets: Vec<Asset>,
}

impl Response {
    pub fn new(document: Document) -> Self {
        Self {
            document,
            progress: Vec::new(),
            partials: Vec::new(),
            assets: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Progress {
    /// Percentage in 0..=100 when the worker knows its total work.
    pub percent: Option<u8>,
    pub message: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureCode {
    Unsupported,
    InvalidInput,
    Unavailable,
    PermissionDenied,
    ResourceLimit,
    Internal,
}

#[derive(Debug)]
pub enum ProtocolError {
    Limit(&'static str),
    Invalid(&'static str),
    Identity,
    Version,
    State(&'static str),
    Wire(serde_json::Error),
    Worker { code: FailureCode, message: String },
    Cancelled,
}

impl fmt::Display for ProtocolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Limit(limit) => write!(f, "plugin protocol limit exceeded ({limit})"),
            Self::Invalid(field) => write!(f, "invalid plugin protocol field ({field})"),
            Self::Identity => f.write_str("plugin session identity mismatch"),
            Self::Version => f.write_str("incompatible plugin protocol or host version"),
            Self::State(stage) => write!(f, "unexpected plugin session state ({stage})"),
            Self::Wire(error) => write!(f, "invalid plugin JSON ({error})"),
            Self::Worker { code, .. } => write!(f, "plugin reported a failure ({code:?})"),
            Self::Cancelled => f.write_str("plugin request cancelled"),
        }
    }
}

impl Error for ProtocolError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Wire(error) => Some(error),
            _ => None,
        }
    }
}

impl From<serde_json::Error> for ProtocolError {
    fn from(value: serde_json::Error) -> Self {
        Self::Wire(value)
    }
}

fn valid_identifier(value: &str) -> bool {
    value.len() <= 80
        && value
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
}
