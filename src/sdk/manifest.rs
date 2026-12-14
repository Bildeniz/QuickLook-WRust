use serde::{Deserialize, Serialize};

use super::{AbiVersion, ProtocolError, SUPPORTED, VersionRange, valid_identifier};

pub const MAX_MANIFEST_BYTES: usize = 16 * 1024;
pub const MANIFEST_SCHEMA_VERSION: u16 = 1;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub schema_version: u16,
    pub id: String,
    pub version: String,
    pub publisher: String,
    pub priority: i32,
    pub formats: Vec<String>,
    pub protocol: VersionRange,
    pub entry_points: EntryPoints,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_host: Option<String>,
    #[serde(default)]
    pub capabilities: Vec<Capability>,
}

impl Manifest {
    /// Plugin IDs double as Windows package directory names.
    pub fn valid_id(id: &str) -> bool {
        valid_identifier(id)
            && valid_path_component(id)
            && !id.contains("..")
            && !id.starts_with("builtin.")
    }

    /// A filename may have a suffix outside the format-token alphabet.
    /// Keep its basename and omit the optional extension in that case.
    pub fn input_extension(extension: &str) -> Option<String> {
        let token = format!(".{}", extension.to_ascii_lowercase());
        valid_format(&token).then_some(token)
    }

    pub fn parse(bytes: &[u8]) -> Result<Self, ProtocolError> {
        if bytes.len() > MAX_MANIFEST_BYTES {
            return Err(ProtocolError::Limit("manifest bytes"));
        }
        let manifest: Self = serde_json::from_slice(bytes)?;
        manifest.validate()?;
        Ok(manifest)
    }

    pub fn validate(&self) -> Result<(), ProtocolError> {
        if self.schema_version != MANIFEST_SCHEMA_VERSION || !Self::valid_id(&self.id) {
            return Err(ProtocolError::Invalid(
                "manifest schema version or plugin ID",
            ));
        }
        if version_number(&self.version).is_none() {
            return Err(ProtocolError::Invalid("plugin version"));
        }
        if self.publisher.trim().is_empty()
            || self.publisher.len() > 128
            || self.publisher.chars().any(char::is_control)
        {
            return Err(ProtocolError::Invalid("manifest publisher"));
        }
        if let Some(min_host) = &self.min_host {
            let min_host =
                version_number(min_host).ok_or(ProtocolError::Invalid("minimum host version"))?;
            let current_host =
                version_number(env!("CARGO_PKG_VERSION")).ok_or(ProtocolError::Version)?;
            if min_host > current_host {
                return Err(ProtocolError::Version);
            }
        }
        self.negotiated_version()?;
        if self.formats.is_empty() || self.formats.len() > 64 {
            return Err(ProtocolError::Limit("manifest formats"));
        }
        for (index, format) in self.formats.iter().enumerate() {
            if !valid_format(format) || self.formats[..index].contains(format) {
                return Err(ProtocolError::Invalid("manifest format"));
            }
        }
        if self.capabilities.len() > 2 {
            return Err(ProtocolError::Limit("manifest capabilities"));
        }
        for (index, capability) in self.capabilities.iter().enumerate() {
            if self.capabilities[..index].contains(capability) {
                return Err(ProtocolError::Invalid("duplicate capability"));
            }
        }
        if self.entry_points.x64.is_none() && self.entry_points.arm64.is_none() {
            return Err(ProtocolError::Invalid("missing manifest entry point"));
        }
        for entry in [&self.entry_points.x64, &self.entry_points.arm64]
            .into_iter()
            .flatten()
        {
            entry.validate()?;
        }
        Ok(())
    }

    pub fn negotiated_version(&self) -> Result<AbiVersion, ProtocolError> {
        SUPPORTED.negotiate(self.protocol)
    }

    pub fn entry_point(&self) -> Option<&EntryPoint> {
        if cfg!(target_arch = "x86_64") {
            self.entry_point_for(Architecture::X64)
        } else if cfg!(target_arch = "aarch64") {
            self.entry_point_for(Architecture::Arm64)
        } else {
            None
        }
    }

    pub fn entry_point_for(&self, architecture: Architecture) -> Option<&EntryPoint> {
        match architecture {
            Architecture::X64 => self.entry_points.x64.as_ref(),
            Architecture::Arm64 => self.entry_points.arm64.as_ref(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Capability {
    CompanionAssets,
    OutputAssets,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Architecture {
    X64,
    Arm64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EntryPoints {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub x64: Option<EntryPoint>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arm64: Option<EntryPoint>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EntryPoint {
    pub path: String,
    pub sha256: String,
}

impl EntryPoint {
    fn validate(&self) -> Result<(), ProtocolError> {
        let path = &self.path;
        if path.len() > 240
            || !path.to_ascii_lowercase().ends_with(".exe")
            || !path.split('/').all(valid_path_component)
        {
            return Err(ProtocolError::Invalid("relative executable entry path"));
        }
        if self.sha256.len() != 64
            || !self
                .sha256
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        {
            return Err(ProtocolError::Invalid("entry SHA-256"));
        }
        Ok(())
    }
}

fn valid_path_component(component: &str) -> bool {
    if component.is_empty()
        || component.ends_with('.')
        || !component
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
    {
        return false;
    }
    let stem = component
        .split('.')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    !matches!(stem.as_str(), "con" | "prn" | "aux" | "nul")
        && !((stem.starts_with("com") || stem.starts_with("lpt"))
            && stem.len() == 4
            && stem.as_bytes()[3].is_ascii_digit())
}

pub(crate) fn valid_format(format: &str) -> bool {
    format.len() <= 40
        && format.strip_prefix('.').is_some_and(|suffix| {
            suffix.split('.').all(|part| {
                part.as_bytes()
                    .first()
                    .is_some_and(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
                    && part.bytes().all(|byte| {
                        byte.is_ascii_lowercase()
                            || byte.is_ascii_digit()
                            || matches!(byte, b'_' | b'-')
                    })
            })
        })
}

pub(crate) fn version_number(version: &str) -> Option<[u32; 3]> {
    let mut parts = version.split('.');
    let mut number = [0; 3];
    for value in &mut number {
        let part = parts.next()?;
        if part.is_empty()
            || part.len() > 10
            || (part.len() > 1 && part.starts_with('0'))
            || !part.bytes().all(|byte| byte.is_ascii_digit())
        {
            return None;
        }
        *value = part.parse().ok()?;
    }
    parts.next().is_none().then_some(number)
}
