# Native preview plugin protocol

A plugin is a Windows executable that reads one request batch from standard input and writes one response batch to standard output. The host renders the reply. The worker receives a display basename and a bounded byte prefix. It can receive explicit companion asset bytes when the manifest declares that capability. The host owns file association, clipboard, navigation, and other user actions. Worker output should use only protocol frames on stdout. Diagnostic output belongs on stderr.

## Manifest

The [manifest schema](plugin-manifest.schema.json) describes the JSON format. The SDK checks semantic constraints that the schema does not express, including the minor version interval, the running host version, reserved Windows path components, and the manifest byte budget. Use `major.minor.patch` with each component a canonical unsigned 32-bit decimal value. Entrypoints use safe relative slash-separated paths ending in `.exe`. `sha256` is the lowercase hex digest of the executable's bytes. The host verifies the selected executable before launching it.

```json
{
  "schema_version": 1,
  "id": "example.echo",
  "version": "1.0.0",
  "publisher": "Example",
  "priority": 10,
  "formats": [".echo"],
  "protocol": { "major": 1, "min_minor": 0, "max_minor": 0 },
  "entry_points": {
    "x64": {
      "path": "bin/echo.exe",
      "sha256": "0000000000000000000000000000000000000000000000000000000000000000"
    }
  },
  "capabilities": []
}
```

Replace the example digest when packaging the worker. Declare an `arm64` entry point if the package includes an ARM64 build. Omit `min_host` to use the default. Add `companion_assets` to opt into incoming asset frames and `output_assets` to opt into outgoing asset frames. These capabilities apply to the data channel. Filesystem and network isolation belong to the host's separate worker policy.

## Discovery, trust and routing

The alpha loads external viewers only when `settings.json` pins their manifest digest. The keys of `trusted_manifests` are package IDs. Each value must equal the 64 lowercase SHA-256 hex digits of the exact `manifest.json` file, including whitespace and line endings. The host first looks under `Plugins/<id>/manifest.json` in the data directory, then under the executable directory. It takes the first valid registration with the approved digest, matching ID, compatible protocol and available platform entry point. The runtime checks the executable bytes against the approved manifest on every launch. Only those verified bytes are staged. A digest pins content. It provides no independent proof of who published it. Approve only packages from a source you trust.

The settings schema permits 32 approvals and 64 viewer overrides. The following fragment shows an override and leaves all external packages disabled.

```json
{
  "schema_version": 1,
  "trusted_manifests": {},
  "viewers": {
    "builtin.text": {
      "enabled": true,
      "priority": -5,
      "formats": [
        { "kind": "extension", "value": ".txt" },
        { "kind": "file_name", "value": "README" }
      ]
    }
  }
}
```

Omitting `formats` preserves the provider's rules. An empty array allows only named opens. Alternatives include `any`, `file`, `directory`, `virtual`, `extension`, `file_name` and `signature`. For a signature, `value` is an object with `offset` and a `bytes` array. The host's extension filter runs before routing. Higher priorities win. Equal priorities favor external viewers, then ascending viewer ID. Probes share a 16 KiB prefix, a 16 KiB read allowance and a cooperative 10 ms deadline. External probes use only declarative rules and never launch the executable.

Declines and probe errors advance to another candidate. A selected viewer failure goes directly to `builtin.info`. A named reopen bypasses matching while retaining enabled and dependency checks. F5 selects automatically again. Reloading settings replaces the registry and its cache for future requests. A pinned result keeps its displayed data and actions until that preview changes.

## Execution and ownership

The host initializes registered providers once per settings snapshot on a content thread. Each open owns a separate session. Its worker prepares, renders and cleans up the session, including failed preparation. A live built-in session can accept serialized updates from its owner. The current Windows viewers return immutable results and release the session after rendering. The UI thread owns the window and menu and applies results only for the current window and generation.

External workers run once per request. The host creates a fresh [AppContainer](https://learn.microsoft.com/en-us/windows/win32/secauthz/implementing-an-appcontainer) with low-privilege restrictions and no network capabilities. It verifies the suspended process token and [job](https://learn.microsoft.com/en-us/windows/win32/procthread/job-objects) membership before resuming. The broker sends no source path or file handle. The current host sends the input prefix and no companion assets. It stages a single executable of at most 64 MiB and restricts child processes and Win32k access. The worker gets standard input and output pipes, a discarded stderr stream, and a wait-only cancellation event whose handle is supplied as a decimal integer in `QUICKLOOK_WRUST_CANCEL_EVENT`.

The job allows one process, 256 MiB of committed memory and two seconds of user CPU time. A five-second wall timeout or cancellation signals the event and allows up to 150 ms for exit before termination. The broker removes the staged image and profile on release. A launch failure never retries outside isolation. Two content threads serve up to 32 waiting jobs. The host retires a stalled thread after eight seconds, rejects late completions and caps the combined active and retiring threads at four.

## Framing and identity

Every frame begins with a four-byte unsigned little-endian JSON byte length. The payload is one UTF-8 JSON object of the form below. JSON numbers in `prefix` and asset `bytes` arrays represent unsigned bytes, 0–255.

```json
{
  "request": { "window": 2, "generation": 5 },
  "nonce": [91, 24, 5, 12, 84, 18, 92, 66, 143, 24, 32, 80, 91, 21, 72, 119],
  "message": { "kind": "close" }
}
```

Window and generation numbers are nonzero. The host chooses a session nonce and checks the nonce, window, and generation on every frame. The nonce is correlation data within the host-owned process channel. The host checks the exact expected plugin ID and version in `hello_ack`, then verifies the ABI. Use the highest shared minor in the common major. ABI 1.0 rejects unexpected or duplicate fields, unknown messages, invalid values, misplaced frames and bytes after close. The package digest stays outside the wire handshake. A worker can use its compiled package ID and version without knowing its own executable digest.

## Request and response order

| Host message | Fields in addition to `kind` |
|---|---|
| `hello` | `host` is `quicklook-wrust`, plus `plugin`, `version`, `offered` version range and `capabilities`. |
| `open` | `input` has `name`, nullable `extension` without a path, nullable `size`, and `prefix` bytes. The extension includes the leading dot and uses lowercase. |
| Asset transfer | `asset_start` has `id`, `media_type` and total `bytes`. One or more `asset_chunk` frames give `id`, contiguous `offset` and a byte array. `asset_end` gives `id`. An empty transfer has no chunks. |
| `cancel` | Optional before `close`. No following asset or open frames. |
| `close` | Ends the batch. |

| Worker message | Fields in addition to `kind` |
|---|---|
| `hello_ack` | Exact `plugin` and `version`, plus `abi` with `major` and `minor`. |
| `progress` | `progress` holds nullable `percent` in 0–100 and `message`. |
| `partial` | `document`, using the same type as the final result. |
| Asset transfer | Same three frames as the host direction. Publish the full asset before a document refers to it. |
| `document` | Final `document`. For an unsuccessful session use `failure` with stable `code` and a short `message`. For a cancelled batch return `cancelled`. |
| `closed` | `released: true` acknowledges that the worker released its request resources. The host verifies process lifetime and cleanup independently. |

Failure codes are `unsupported`, `invalid_input`, `unavailable`, `permission_denied`, `resource_limit` and `internal`. The response decoder inspects the release acknowledgement and exact end of the stream even after a worker error. One-shot execution submits the host batch before collecting the finished reply. Progress and partial documents are bounded protocol records. Runtime cancellation of an already launched worker is enforced at the process boundary.

## Content and resource limits

`Document` has a tagged `content` value with `kind` `metadata`, `text`, `table`, `tree`, `image`, `pages`, or `media`. `severity` and `presentation` give optional host display hints. Text spans contain ordered, nonoverlapping UTF-8 byte offsets. Trees use a flat node list with an optional index pointing to an earlier parent. Image and page descriptors refer to a completed asset ID rather than an executable or filesystem path. The native host can present the bounded `display_text()` fallback for each content type.

`actions` offers typed `open`, `open_with`, `copy_path`, `reload`, `reopen` and `navigate` entries. They target the current host preview. `reopen` names a registered viewer ID. A navigation target names a one-based `line` or `page`, `previous`, or `next`. The host exposes only the actions it can handle and executes them after an explicit user choice. ABI 1.0 resolves these actions in the host UI during the life of the preview. The one-shot process exits when its batch closes.

| Resource | Maximum |
|---|---:|
| Manifest | 16 KiB |
| Input prefix | 64 KiB |
| Frame payload | 512 KiB |
| Whole batch, including length headers | 2 MiB and 128 frames |
| Assets in one direction | 16 assets, 256 KiB decoded bytes total, 16 KiB per chunk |
| Worker progress and partial documents | 32 and 16 |
| Plain-text display and semantic text per document | 256 KiB each |

The SDK also bounds document actions, table sizes, tree depth, image dimensions, and text spans. Non-contiguous and abandoned transfers fail the session. Successful close ends the worker's lease. The host owns any bounded payload it retains for display.

## Action replies

The host owns the interaction after the one-shot worker exits. When the user chooses an action, the host resolves it against the originating window and generation and produces an `ActionReply` locally. The status is `applied` when the host accepts the operation, `unavailable` when it cannot perform it, or `stale` when the original preview has closed or changed. A stale reply retains the original request identity.

The SDK can encode this result as a single independent `action_reply` frame. It uses the same length prefix, request, nonce, frame limit and action validation as the preview protocol. The decoder checks the expected window, generation and nonce, and rejects trailing bytes. The preview batch ends at `closed`. A reply to a later user interaction stays with the host.

```json
{
  "request": { "window": 2, "generation": 5 },
  "nonce": [91, 24, 5, 12, 84, 18, 92, 66, 143, 24, 32, 80, 91, 21, 72, 119],
  "message": {
    "kind": "action_reply",
    "action": { "kind": "navigate", "target": { "kind": "line", "number": 2 } },
    "status": "applied"
  }
}
```

## Minimal worker

```rust
use std::io::{self, Read, Write};
use rusty_quicklook::sdk::{self, Action, Document, Response};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut batch = Vec::new();
    io::stdin().lock().take(sdk::MAX_WIRE_BYTES as u64 + 1).read_to_end(&mut batch)?;
    let request = sdk::decode_request_for("example.echo", "1.0.0", sdk::SUPPORTED, &batch)?;
    let reply = if request.cancelled {
        sdk::encode_cancelled_response(&request)?
    } else {
        let mut document = Document::text(String::from_utf8_lossy(&request.input.prefix).replace('\0', "�"));
        document.actions.push(Action::Reload);
        sdk::encode_response_for(&request, &Response::new(document))?
    };
    io::stdout().lock().write_all(&reply)?;
    Ok(())
}
```
