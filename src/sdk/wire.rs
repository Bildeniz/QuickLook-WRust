use serde::{Deserialize, Serialize};

use crate::controller::RequestId;

use super::manifest::{valid_format, version_number};
use super::{
    AbiVersion, Action, ActionReply, ActionStatus, Asset, Capability, Document, FailureCode,
    HOST_ID, Input, MAX_ASSET_BYTES, MAX_ASSET_CHUNK, MAX_FRAME_BYTES, MAX_INPUT_PREFIX,
    MAX_WIRE_BYTES, Manifest, Nonce, Progress, ProtocolError, Request, Response, SUPPORTED,
    VersionRange, valid_identifier,
};

#[cfg(test)]
#[path = "test_wire.rs"]
mod tests;

const MAX_FRAMES: usize = 128;
const MAX_ASSETS: usize = 16;
const MAX_PROGRESS: usize = 32;
const MAX_PARTIALS: usize = 16;
const MAX_STATUS: usize = 512;

/// A host-local interaction can outlive a one-shot worker's response batch.
pub fn encode_action_reply(reply: &ActionReply, nonce: Nonce) -> Result<Vec<u8>, ProtocolError> {
    let mut output = Encoder::new(reply.request, nonce)?;
    reply.action.validate()?;
    output.push(Message::ActionReply {
        action: reply.action.clone(),
        status: reply.status,
    })?;
    Ok(output.bytes)
}

/// Accept exactly one reply matching the originating request and nonce.
pub fn decode_action_reply(
    request: RequestId,
    nonce: Nonce,
    bytes: &[u8],
) -> Result<ActionReply, ProtocolError> {
    validate_session(request, nonce)?;
    let mut input = Decoder::new(bytes)?;
    let Some(Message::ActionReply { action, status }) = input.next_for(request, nonce)? else {
        return Err(ProtocolError::State("expected an action reply"));
    };
    action.validate()?;
    if !input.remaining.is_empty() {
        return Err(ProtocolError::State("data after action reply"));
    }
    Ok(ActionReply {
        request,
        action,
        status,
    })
}

pub fn encode_request(
    manifest: &Manifest,
    request: RequestId,
    nonce: Nonce,
    input: &Input,
) -> Result<Vec<u8>, ProtocolError> {
    encode_host_batch(manifest, request, nonce, input, false)
}

pub fn encode_cancelled_request(
    manifest: &Manifest,
    request: RequestId,
    nonce: Nonce,
    input: &Input,
) -> Result<Vec<u8>, ProtocolError> {
    encode_host_batch(manifest, request, nonce, input, true)
}

fn encode_host_batch(
    manifest: &Manifest,
    request: RequestId,
    nonce: Nonce,
    input: &Input,
    cancel: bool,
) -> Result<Vec<u8>, ProtocolError> {
    manifest.validate()?;
    let mut output = Encoder::new(request, nonce)?;
    validate_open(
        &input.name,
        input.extension.as_deref(),
        input.size,
        input.prefix.len(),
    )?;
    let open = OpenInput {
        name: input.name.clone(),
        extension: input.extension.clone(),
        size: input.size,
        prefix: input.prefix.clone(),
    };
    validate_assets(
        &input.assets,
        &manifest.capabilities,
        Capability::CompanionAssets,
    )?;
    output.push(Message::Hello {
        host: HOST_ID.into(),
        plugin: manifest.id.clone(),
        version: manifest.version.clone(),
        offered: SUPPORTED,
        capabilities: manifest.capabilities.clone(),
    })?;
    output.push(Message::Open { input: open })?;
    for asset in &input.assets {
        output.asset(asset)?;
    }
    if cancel {
        output.push(Message::Cancel {})?;
    }
    output.push(Message::Close {})?;
    Ok(output.bytes)
}

pub fn decode_request(manifest: &Manifest, bytes: &[u8]) -> Result<Request, ProtocolError> {
    manifest.validate()?;
    let request = decode_request_for(&manifest.id, &manifest.version, manifest.protocol, bytes)?;
    if request.capabilities != manifest.capabilities {
        return Err(ProtocolError::Identity);
    }
    Ok(request)
}

/// Worker entry point. Package files and executable digests are verified by the host.
pub fn decode_request_for(
    plugin_id: &str,
    plugin_version: &str,
    supported: VersionRange,
    bytes: &[u8],
) -> Result<Request, ProtocolError> {
    if !Manifest::valid_id(plugin_id) || version_number(plugin_version).is_none() {
        return Err(ProtocolError::Invalid("worker identity"));
    }
    let mut input = Decoder::new(bytes)?;
    let Some(first) = input.next()? else {
        return Err(ProtocolError::State("missing host hello"));
    };
    let request = first.request;
    let nonce = first.nonce;
    validate_session(request, nonce)?;
    let Message::Hello {
        host,
        plugin,
        version,
        offered,
        capabilities,
    } = first.message
    else {
        return Err(ProtocolError::State("missing host hello"));
    };
    if host != HOST_ID || plugin != plugin_id || version != plugin_version {
        return Err(ProtocolError::Identity);
    }
    let abi = supported.negotiate(offered)?;
    validate_capabilities(&capabilities)?;

    let Some(Message::Open { input: open }) = input.next_for(request, nonce)? else {
        return Err(ProtocolError::State("missing open request"));
    };
    open.validate()?;
    let mut assets = Transfers::default();
    let mut cancelled = false;
    loop {
        match input.next_for(request, nonce)? {
            Some(Message::Close {}) => {
                assets.finished()?;
                input.require_end()?;
                break;
            }
            Some(Message::Cancel {}) if !cancelled => {
                assets.finished()?;
                cancelled = true;
            }
            Some(message) if message.is_asset() && !cancelled => {
                require_capability(&capabilities, Capability::CompanionAssets)?;
                assets.accept(message)?;
            }
            _ => {
                return Err(ProtocolError::State(
                    "host open/asset/cancel/close ordering",
                ));
            }
        }
    }
    Ok(Request {
        request,
        nonce,
        abi,
        input: Input {
            name: open.name,
            extension: open.extension,
            size: open.size,
            prefix: open.prefix,
            assets: assets.complete,
        },
        capabilities,
        cancelled,
        plugin_id: plugin,
        plugin_version: version,
    })
}

pub fn encode_response(
    manifest: &Manifest,
    request: &Request,
    response: &Response,
) -> Result<Vec<u8>, ProtocolError> {
    manifest.validate()?;
    if manifest.id != request.plugin_id
        || manifest.version != request.plugin_version
        || manifest.capabilities != request.capabilities
    {
        return Err(ProtocolError::Identity);
    }
    encode_response_for(request, response)
}

/// Produce a worker reply with a final document and a release acknowledgement.
pub fn encode_response_for(
    request: &Request,
    response: &Response,
) -> Result<Vec<u8>, ProtocolError> {
    if request.cancelled {
        return Err(ProtocolError::State(
            "cancelled request needs cancellation acknowledgement",
        ));
    }
    validate_assets(
        &response.assets,
        &request.capabilities,
        Capability::OutputAssets,
    )?;
    if response.progress.len() > MAX_PROGRESS || response.partials.len() > MAX_PARTIALS {
        return Err(ProtocolError::Limit("worker progress or partial count"));
    }
    let has_asset = |id: &str| response.assets.iter().any(|asset| asset.id == id);
    response.document.validate(has_asset)?;
    let mut output = start_response(request)?;
    for asset in &response.assets {
        output.asset(asset)?;
    }
    for progress in &response.progress {
        validate_progress(progress)?;
        output.push(Message::Progress {
            progress: progress.clone(),
        })?;
    }
    for partial in &response.partials {
        partial.validate(has_asset)?;
        output.push(Message::Partial {
            document: partial.clone(),
        })?;
    }
    output.push(Message::Document {
        document: response.document.clone(),
    })?;
    close_response(output)
}

pub fn encode_cancelled_response(request: &Request) -> Result<Vec<u8>, ProtocolError> {
    if !request.cancelled {
        return Err(ProtocolError::State("request was not cancelled"));
    }
    let mut output = start_response(request)?;
    output.push(Message::Cancelled {})?;
    close_response(output)
}

pub fn encode_failure(
    request: &Request,
    code: FailureCode,
    message: &str,
) -> Result<Vec<u8>, ProtocolError> {
    if request.cancelled {
        return Err(ProtocolError::State(
            "cancelled request needs cancellation acknowledgement",
        ));
    }
    validate_status(message)?;
    let mut output = start_response(request)?;
    output.push(Message::Failure {
        code,
        message: message.into(),
    })?;
    close_response(output)
}

fn start_response(request: &Request) -> Result<Encoder, ProtocolError> {
    let mut output = Encoder::new(request.request, request.nonce)?;
    output.push(Message::HelloAck {
        plugin: request.plugin_id.clone(),
        version: request.plugin_version.clone(),
        abi: request.abi,
    })?;
    Ok(output)
}

fn close_response(mut output: Encoder) -> Result<Vec<u8>, ProtocolError> {
    output.push(Message::Closed { released: true })?;
    Ok(output.bytes)
}

pub fn decode_response(
    manifest: &Manifest,
    request: RequestId,
    nonce: Nonce,
    bytes: &[u8],
) -> Result<Response, ProtocolError> {
    match decode_worker_batch(manifest, request, nonce, bytes, false)? {
        Some(response) => Ok(response),
        None => Err(ProtocolError::Cancelled),
    }
}

pub fn decode_cancelled_response(
    manifest: &Manifest,
    request: RequestId,
    nonce: Nonce,
    bytes: &[u8],
) -> Result<(), ProtocolError> {
    match decode_worker_batch(manifest, request, nonce, bytes, true)? {
        None => Ok(()),
        Some(_) => Err(ProtocolError::State(
            "expected cancellation acknowledgement",
        )),
    }
}

fn decode_worker_batch(
    manifest: &Manifest,
    request: RequestId,
    nonce: Nonce,
    bytes: &[u8],
    cancelled: bool,
) -> Result<Option<Response>, ProtocolError> {
    manifest.validate()?;
    validate_session(request, nonce)?;
    let mut input = Decoder::new(bytes)?;
    let Some(Message::HelloAck {
        plugin,
        version,
        abi,
    }) = input.next_for(request, nonce)?
    else {
        return Err(ProtocolError::State("missing worker hello acknowledgement"));
    };
    if plugin != manifest.id || version != manifest.version {
        return Err(ProtocolError::Identity);
    }
    if abi != manifest.negotiated_version()? {
        return Err(ProtocolError::Version);
    }

    let mut progress = Vec::new();
    let mut partials = Vec::new();
    let mut assets = Transfers::default();
    let outcome = loop {
        match input.next_for(request, nonce)? {
            Some(Message::Progress { progress: update }) if !cancelled => {
                if progress.len() == MAX_PROGRESS {
                    return Err(ProtocolError::Limit("worker progress count"));
                }
                validate_progress(&update)?;
                progress.push(update);
            }
            Some(Message::Partial { document }) if !cancelled => {
                if partials.len() == MAX_PARTIALS {
                    return Err(ProtocolError::Limit("worker partial count"));
                }
                document.validate(|id| assets.contains(id))?;
                partials.push(document);
            }
            Some(Message::Document { document }) if !cancelled => {
                document.validate(|id| assets.contains(id))?;
                break Ok(Some(Response {
                    document,
                    progress,
                    partials,
                    assets: std::mem::take(&mut assets.complete),
                }));
            }
            Some(Message::Failure { code, message }) if !cancelled => {
                validate_status(&message)?;
                break Err(ProtocolError::Worker { code, message });
            }
            Some(Message::Cancelled {}) if cancelled => break Ok(None),
            Some(message) if message.is_asset() && !cancelled => {
                require_capability(&manifest.capabilities, Capability::OutputAssets)?;
                assets.accept(message)?;
            }
            _ => return Err(ProtocolError::State("worker result ordering")),
        }
    };
    assets.finished()?;
    if !matches!(
        input.next_for(request, nonce)?,
        Some(Message::Closed { released: true })
    ) {
        return Err(ProtocolError::State(
            "missing worker release acknowledgement",
        ));
    }
    input.require_end()?;
    outcome
}

fn validate_session(request: RequestId, nonce: Nonce) -> Result<(), ProtocolError> {
    if request.window == 0 || request.generation == 0 || nonce == [0; 16] {
        return Err(ProtocolError::Identity);
    }
    Ok(())
}

fn validate_progress(progress: &Progress) -> Result<(), ProtocolError> {
    if progress.percent.is_some_and(|value| value > 100) {
        return Err(ProtocolError::Invalid("progress percentage"));
    }
    validate_status(&progress.message)
}

fn validate_status(status: &str) -> Result<(), ProtocolError> {
    if status.len() > MAX_STATUS {
        return Err(ProtocolError::Limit("worker status bytes"));
    }
    if status.chars().any(char::is_control) {
        return Err(ProtocolError::Invalid("worker status"));
    }
    Ok(())
}

fn validate_capabilities(capabilities: &[Capability]) -> Result<(), ProtocolError> {
    if capabilities.len() > 2 || (capabilities.len() == 2 && capabilities[0] == capabilities[1]) {
        return Err(ProtocolError::Invalid("session capabilities"));
    }
    Ok(())
}

fn require_capability(
    capabilities: &[Capability],
    required: Capability,
) -> Result<(), ProtocolError> {
    if !capabilities.contains(&required) {
        return Err(ProtocolError::Invalid("asset transfer capability"));
    }
    Ok(())
}

fn validate_assets(
    assets: &[Asset],
    capabilities: &[Capability],
    required: Capability,
) -> Result<(), ProtocolError> {
    if assets.is_empty() {
        return Ok(());
    }
    require_capability(capabilities, required)?;
    if assets.len() > MAX_ASSETS {
        return Err(ProtocolError::Limit("asset count"));
    }
    let mut total = 0usize;
    for (index, asset) in assets.iter().enumerate() {
        validate_asset_header(&asset.id, &asset.media_type)?;
        if assets[..index]
            .iter()
            .any(|previous| previous.id == asset.id)
        {
            return Err(ProtocolError::Invalid("duplicate asset ID"));
        }
        total = total.saturating_add(asset.bytes.len());
        if total > MAX_ASSET_BYTES {
            return Err(ProtocolError::Limit("total asset bytes"));
        }
    }
    Ok(())
}

fn validate_asset_header(id: &str, media_type: &str) -> Result<(), ProtocolError> {
    let valid_part = |value: &str| {
        !value.is_empty()
            && value.bytes().all(|byte| {
                byte.is_ascii_lowercase()
                    || byte.is_ascii_digit()
                    || matches!(byte, b'.' | b'+' | b'-')
            })
    };
    if !valid_identifier(id)
        || media_type.len() > 80
        || !media_type
            .split_once('/')
            .is_some_and(|(left, right)| valid_part(left) && valid_part(right))
    {
        return Err(ProtocolError::Invalid("asset ID or MIME type"));
    }
    Ok(())
}

#[derive(Default)]
struct Transfers {
    active: Option<(Asset, usize)>,
    complete: Vec<Asset>,
    declared: usize,
}

impl Transfers {
    fn accept(&mut self, message: Message) -> Result<(), ProtocolError> {
        match message {
            Message::AssetStart {
                id,
                media_type,
                bytes,
            } => {
                if self.active.is_some() || self.contains(&id) {
                    return Err(ProtocolError::State(
                        "overlapping or duplicate asset transfer",
                    ));
                }
                validate_asset_header(&id, &media_type)?;
                let bytes = bytes as usize;
                self.declared = self.declared.saturating_add(bytes);
                if self.declared > MAX_ASSET_BYTES || self.complete.len() == MAX_ASSETS {
                    return Err(ProtocolError::Limit("asset budget"));
                }
                self.active = Some((
                    Asset {
                        id,
                        media_type,
                        bytes: Vec::new(),
                    },
                    bytes,
                ));
            }
            Message::AssetChunk { id, offset, bytes } => {
                let (asset, declared) = self
                    .active
                    .as_mut()
                    .ok_or(ProtocolError::State("asset chunk without start"))?;
                if asset.id != id || asset.bytes.len() != offset as usize {
                    return Err(ProtocolError::State("asset chunk identity or offset"));
                }
                if bytes.is_empty()
                    || bytes.len() > MAX_ASSET_CHUNK
                    || asset.bytes.len() + bytes.len() > *declared
                {
                    return Err(ProtocolError::Limit("asset chunk bytes"));
                }
                asset.bytes.extend(bytes);
            }
            Message::AssetEnd { id } => {
                let (asset, declared) = self
                    .active
                    .take()
                    .ok_or(ProtocolError::State("asset end without start"))?;
                if asset.id != id || asset.bytes.len() != declared {
                    return Err(ProtocolError::State("incomplete asset"));
                }
                self.complete.push(asset);
            }
            _ => return Err(ProtocolError::State("unexpected asset message")),
        }
        Ok(())
    }

    fn contains(&self, id: &str) -> bool {
        self.complete.iter().any(|asset| asset.id == id)
    }

    fn finished(&self) -> Result<(), ProtocolError> {
        if self.active.is_some() {
            return Err(ProtocolError::State("abandoned asset transfer"));
        }
        Ok(())
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Packet {
    request: RequestId,
    nonce: Nonce,
    message: Message,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Message {
    ActionReply {
        action: Action,
        status: ActionStatus,
    },
    Hello {
        host: String,
        plugin: String,
        version: String,
        offered: VersionRange,
        capabilities: Vec<Capability>,
    },
    HelloAck {
        plugin: String,
        version: String,
        abi: AbiVersion,
    },
    Open {
        input: OpenInput,
    },
    Cancel {},
    Close {},
    Progress {
        progress: Progress,
    },
    Partial {
        document: Document,
    },
    Document {
        document: Document,
    },
    Failure {
        code: FailureCode,
        message: String,
    },
    Cancelled {},
    Closed {
        released: bool,
    },
    AssetStart {
        id: String,
        media_type: String,
        bytes: u32,
    },
    AssetChunk {
        id: String,
        offset: u32,
        bytes: Vec<u8>,
    },
    AssetEnd {
        id: String,
    },
}

impl Message {
    fn is_asset(&self) -> bool {
        matches!(
            self,
            Self::AssetStart { .. } | Self::AssetChunk { .. } | Self::AssetEnd { .. }
        )
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct OpenInput {
    name: String,
    extension: Option<String>,
    size: Option<u64>,
    prefix: Vec<u8>,
}

impl OpenInput {
    fn validate(&self) -> Result<(), ProtocolError> {
        validate_open(
            &self.name,
            self.extension.as_deref(),
            self.size,
            self.prefix.len(),
        )
    }
}

fn validate_open(
    name: &str,
    extension: Option<&str>,
    size: Option<u64>,
    prefix_length: usize,
) -> Result<(), ProtocolError> {
    if name.is_empty()
        || name.len() > 1024
        || name.contains(['/', '\\', ':'])
        || name.chars().any(char::is_control)
    {
        return Err(ProtocolError::Invalid("input basename"));
    }
    if extension.is_some_and(|extension| !valid_format(extension)) {
        return Err(ProtocolError::Invalid("input extension"));
    }
    if prefix_length > MAX_INPUT_PREFIX {
        return Err(ProtocolError::Limit("input prefix"));
    }
    if size.is_some_and(|size| prefix_length as u64 > size) {
        return Err(ProtocolError::Invalid("prefix exceeds source size"));
    }
    Ok(())
}

struct Encoder {
    bytes: Vec<u8>,
    request: RequestId,
    nonce: Nonce,
    frames: usize,
}

impl Encoder {
    fn new(request: RequestId, nonce: Nonce) -> Result<Self, ProtocolError> {
        validate_session(request, nonce)?;
        Ok(Self {
            bytes: Vec::new(),
            request,
            nonce,
            frames: 0,
        })
    }

    fn push(&mut self, message: Message) -> Result<(), ProtocolError> {
        let payload = serde_json::to_vec(&Packet {
            request: self.request,
            nonce: self.nonce,
            message,
        })?;
        if payload.len() > MAX_FRAME_BYTES
            || self.bytes.len() + 4 + payload.len() > MAX_WIRE_BYTES
            || self.frames == MAX_FRAMES
        {
            return Err(ProtocolError::Limit("frame or batch size"));
        }
        self.bytes.extend((payload.len() as u32).to_le_bytes());
        self.bytes.extend(payload);
        self.frames += 1;
        Ok(())
    }

    fn asset(&mut self, asset: &Asset) -> Result<(), ProtocolError> {
        self.push(Message::AssetStart {
            id: asset.id.clone(),
            media_type: asset.media_type.clone(),
            bytes: asset.bytes.len() as u32,
        })?;
        for (index, chunk) in asset.bytes.chunks(MAX_ASSET_CHUNK).enumerate() {
            self.push(Message::AssetChunk {
                id: asset.id.clone(),
                offset: (index * MAX_ASSET_CHUNK) as u32,
                bytes: chunk.to_vec(),
            })?;
        }
        self.push(Message::AssetEnd {
            id: asset.id.clone(),
        })
    }
}

struct Decoder<'a> {
    remaining: &'a [u8],
    frames: usize,
}

impl<'a> Decoder<'a> {
    fn new(bytes: &'a [u8]) -> Result<Self, ProtocolError> {
        if bytes.len() > MAX_WIRE_BYTES {
            return Err(ProtocolError::Limit("wire batch bytes"));
        }
        Ok(Self {
            remaining: bytes,
            frames: 0,
        })
    }

    fn next(&mut self) -> Result<Option<Packet>, ProtocolError> {
        if self.remaining.is_empty() {
            return Ok(None);
        }
        let Some((length, bytes)) = self.remaining.split_first_chunk::<4>() else {
            return Err(ProtocolError::State("truncated frame length"));
        };
        let length = u32::from_le_bytes(*length) as usize;
        if length == 0 || length > MAX_FRAME_BYTES || self.frames == MAX_FRAMES {
            return Err(ProtocolError::Limit("frame length or count"));
        }
        let Some((payload, remaining)) = bytes.split_at_checked(length) else {
            return Err(ProtocolError::State("truncated frame body"));
        };
        let packet = serde_json::from_slice(payload)?;
        self.remaining = remaining;
        self.frames += 1;
        Ok(Some(packet))
    }

    fn next_for(
        &mut self,
        request: RequestId,
        nonce: Nonce,
    ) -> Result<Option<Message>, ProtocolError> {
        match self.next()? {
            Some(packet) if packet.request == request && packet.nonce == nonce => {
                Ok(Some(packet.message))
            }
            Some(_) => Err(ProtocolError::Identity),
            None => Ok(None),
        }
    }

    fn require_end(&self) -> Result<(), ProtocolError> {
        if !self.remaining.is_empty() {
            return Err(ProtocolError::State("data after close"));
        }
        Ok(())
    }
}
