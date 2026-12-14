//! Standalone conformance fixture for the native one-shot worker contract.
use quicklook_wrust::sdk::{self, Action, Document, NavigationTarget, Response};
use std::io::{self, Read, Write};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut bytes = Vec::new();
    io::stdin()
        .take(sdk::MAX_WIRE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    let request = sdk::decode_request_for("fixture.echo", "1.0.0", sdk::SUPPORTED, &bytes)?;
    let text = std::str::from_utf8(&request.input.prefix)?;
    let mut document = Document::text(format!("Worker preview\n{text}"));
    document.actions.push(Action::Navigate {
        target: NavigationTarget::Line { number: 2 },
    });
    let response = sdk::encode_response_for(&request, &Response::new(document))?;
    io::stdout().write_all(&response)?;
    Ok(())
}
