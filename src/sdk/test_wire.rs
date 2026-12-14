use super::*;
use crate::sdk::{Content, NavigationTarget, TextRole, TextSpan};

const REQUEST: RequestId = RequestId {
    window: 3,
    generation: 7,
};
const NONCE: Nonce = [42; 16];

const EXAMPLE: &str = r#"{
    "schema_version":1, "id":"fixture.echo", "version":"1.0.0", "publisher":"Fixture",
    "priority":4, "formats":[".fx", ".tar.fx"], "protocol":{"major":1,"min_minor":0,"max_minor":0},
    "entry_points":{"x64":{"path":"bin/fixture.exe","sha256":"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"}},
    "capabilities":["companion_assets","output_assets"]
}"#;

fn manifest() -> Manifest {
    Manifest::parse(EXAMPLE.as_bytes()).unwrap()
}

fn fixture() -> Input {
    Input {
        name: "Örnek.fx".into(),
        extension: Some(".fx".into()),
        size: Some(9),
        prefix: b"one\ntwo\n".to_vec(),
        assets: Vec::new(),
    }
}

fn request() -> Request {
    let bytes = encode_request(&manifest(), REQUEST, NONCE, &fixture()).unwrap();
    decode_request_for("fixture.echo", "1.0.0", SUPPORTED, &bytes).unwrap()
}

fn sample_asset(id: &str, bytes: usize) -> Asset {
    Asset {
        id: id.into(),
        media_type: "image/png".into(),
        bytes: vec![255; bytes],
    }
}

#[test]
fn action_replies_are_single_frames_bound_to_the_original_session() {
    let newer = RequestId {
        generation: REQUEST.generation + 1,
        ..REQUEST
    };
    for status in [
        ActionStatus::Applied,
        ActionStatus::Unavailable,
        ActionStatus::Stale,
    ] {
        let reply = ActionReply {
            request: REQUEST,
            action: Action::Reopen {
                viewer: "builtin.text".into(),
            },
            status,
        };
        let frame = encode_action_reply(&reply, NONCE).unwrap();
        assert_eq!(decode_action_reply(REQUEST, NONCE, &frame).unwrap(), reply);
        assert!(matches!(
            decode_action_reply(newer, NONCE, &frame),
            Err(ProtocolError::Identity)
        ));
        assert!(matches!(
            decode_action_reply(REQUEST, [7; 16], &frame),
            Err(ProtocolError::Identity)
        ));
        assert!(decode_action_reply(REQUEST, NONCE, &frame.repeat(2)).is_err());
        assert!(decode_response(&manifest(), REQUEST, NONCE, &frame).is_err());
    }
    let mut malformed = Encoder::new(REQUEST, NONCE).unwrap();
    malformed
        .push(Message::ActionReply {
            action: Action::Navigate {
                target: NavigationTarget::Line { number: 0 },
            },
            status: ActionStatus::Applied,
        })
        .unwrap();
    assert!(matches!(
        decode_action_reply(REQUEST, NONCE, &malformed.bytes),
        Err(ProtocolError::Invalid("navigation index"))
    ));
}

#[test]
fn fake_plugin_round_trip_returns_action_and_bounded_assets() {
    let manifest = manifest();
    let mut item = fixture();
    item.assets
        .push(sample_asset("companion", MAX_ASSET_CHUNK + 1));
    let host = encode_request(&manifest, REQUEST, NONCE, &item).unwrap();
    let worker = decode_request_for("fixture.echo", "1.0.0", SUPPORTED, &host).unwrap();
    assert_eq!(worker.input, item);
    let mut document = Document::new(Content::Image {
        asset: "thumbnail".into(),
        description: "fixture image".into(),
        width: 10,
        height: 20,
    });
    document.actions.push(Action::Navigate {
        target: NavigationTarget::Line { number: 2 },
    });
    let mut response = Response::new(document);
    response.progress.push(Progress {
        percent: Some(50),
        message: "Rendering".into(),
    });
    response.partials.push(Document::text("one".into()));
    response
        .assets
        .push(sample_asset("thumbnail", MAX_ASSET_CHUNK + 7));
    let reply = encode_response_for(&worker, &response).unwrap();
    let received = decode_response(&manifest, REQUEST, NONCE, &reply).unwrap();
    assert_eq!(received, response);
    assert_eq!(
        received.document.display_text(),
        "Image, 10 × 20\nfixture image"
    );
    assert_eq!(received.document.actions[0].label(), "Go to line 2");
}

#[test]
fn discovery_and_input_tokens_keep_windows_names_out_of_the_manifest_namespace() {
    assert!(Manifest::valid_id("fixture.echo"));
    for invalid in [
        "builtin.text",
        "nul.worker",
        "com1",
        "a..b",
        "..",
        "a/b",
        "a\\b",
        "a.",
    ] {
        assert!(!Manifest::valid_id(invalid), "{invalid}");
    }
    assert_eq!(Manifest::input_extension("TXT").as_deref(), Some(".txt"));
    assert_eq!(Manifest::input_extension("Türkçe"), None);
    assert_eq!(Manifest::input_extension(""), None);
}

#[test]
fn manifest_rejects_extra_fields_and_bad_paths_versions_and_hashes() {
    let invalid = [
        EXAMPLE.replace("\"priority\":4", "\"priority\":4,\"executable\":\"x\""),
        EXAMPLE.replace("bin/fixture.exe", "bin/../fixture.exe"),
        EXAMPLE.replace("bin/fixture.exe", "C:/fixture.exe"),
        EXAMPLE.replace("bin/fixture.exe", "bin/COM1.exe"),
        EXAMPLE.replace("bin/fixture.exe", "bin/fixture.dll"),
        EXAMPLE.replace("0123456789abcdef", "0123456789ABCDEF"),
        EXAMPLE.replace("1.0.0", "01.0.0"),
        EXAMPLE.replace("\"priority\":4", "\"priority\":4,\"min_host\":\"999.0.0\""),
        EXAMPLE.replace(".tar.fx", ".fx"),
        EXAMPLE.replace("\"output_assets\"", "\"companion_assets\""),
    ];
    for case in invalid {
        assert!(Manifest::parse(case.as_bytes()).is_err(), "accepted {case}");
    }
    assert_eq!(manifest().entry_points.x64.unwrap().path, "bin/fixture.exe");
    assert!(matches!(
        Manifest::parse(&vec![b' '; super::super::MAX_MANIFEST_BYTES + 1]),
        Err(ProtocolError::Limit(_))
    ));
}

#[test]
fn negotiation_and_session_identity_are_checked_on_every_frame() {
    let left = VersionRange {
        major: 1,
        min_minor: 2,
        max_minor: 5,
    };
    let right = VersionRange {
        major: 1,
        min_minor: 3,
        max_minor: 7,
    };
    assert_eq!(left.negotiate(right).unwrap().minor, 5);
    assert!(matches!(
        left.negotiate(SUPPORTED),
        Err(ProtocolError::Version)
    ));
    let worker = request();
    let mut wrong_abi = worker.clone();
    wrong_abi.abi.minor = 9;
    let response = Response::new(Document::metadata("ok".into()));
    let malformed = encode_response_for(&wrong_abi, &response).unwrap();
    assert!(matches!(
        decode_response(&manifest(), REQUEST, NONCE, &malformed),
        Err(ProtocolError::Version)
    ));

    let mut output = start_response(&worker).unwrap();
    output.nonce = [73; 16];
    output
        .push(Message::Document {
            document: response.document,
        })
        .unwrap();
    let bytes = close_response(output).unwrap();
    assert!(matches!(
        decode_response(&manifest(), REQUEST, NONCE, &bytes),
        Err(ProtocolError::Identity)
    ));
    assert!(matches!(
        encode_request(&manifest(), REQUEST, [0; 16], &fixture()),
        Err(ProtocolError::Identity)
    ));
}

#[test]
fn release_acknowledgement_is_required_for_success_failure_and_cancellation() {
    let manifest = manifest();
    let batch = encode_cancelled_request(&manifest, REQUEST, NONCE, &fixture()).unwrap();
    let worker = decode_request(&manifest, &batch).unwrap();
    assert!(worker.cancelled);
    let reply = encode_cancelled_response(&worker).unwrap();
    decode_cancelled_response(&manifest, REQUEST, NONCE, &reply).unwrap();
    assert!(decode_response(&manifest, REQUEST, NONCE, &reply).is_err());
    assert!(
        decode_cancelled_response(&manifest, REQUEST, NONCE, &reply[..reply.len() - 1]).is_err()
    );

    let failure =
        encode_failure(&request(), FailureCode::Unsupported, "Unsupported format").unwrap();
    assert!(matches!(
        decode_response(&manifest, REQUEST, NONCE, &failure),
        Err(ProtocolError::Worker {
            code: FailureCode::Unsupported,
            ..
        })
    ));
    let mut output = start_response(&request()).unwrap();
    output
        .push(Message::Failure {
            code: FailureCode::Internal,
            message: "Error".into(),
        })
        .unwrap();
    output.push(Message::Closed { released: false }).unwrap();
    assert!(matches!(
        decode_response(&manifest, REQUEST, NONCE, &output.bytes),
        Err(ProtocolError::State(_))
    ));
}

#[test]
fn abandoned_or_noncontiguous_transfers_are_rejected() {
    let mut output = start_response(&request()).unwrap();
    output
        .push(Message::AssetStart {
            id: "test".into(),
            media_type: "text/plain".into(),
            bytes: 24,
        })
        .unwrap();
    output
        .push(Message::Document {
            document: Document::text("ok".into()),
        })
        .unwrap();
    let bytes = close_response(output).unwrap();
    assert!(matches!(
        decode_response(&manifest(), REQUEST, NONCE, &bytes),
        Err(ProtocolError::State("abandoned asset transfer"))
    ));

    let mut output = start_response(&request()).unwrap();
    output
        .push(Message::AssetStart {
            id: "test".into(),
            media_type: "text/plain".into(),
            bytes: 2,
        })
        .unwrap();
    output
        .push(Message::AssetChunk {
            id: "test".into(),
            offset: 1,
            bytes: vec![1],
        })
        .unwrap();
    assert!(matches!(
        decode_response(&manifest(), REQUEST, NONCE, &output.bytes),
        Err(ProtocolError::State("asset chunk identity or offset"))
    ));
}

#[test]
fn malformed_extra_or_oversized_frames_are_rejected() {
    let oversized = ((MAX_FRAME_BYTES + 1) as u32).to_le_bytes();
    assert!(matches!(
        decode_response(&manifest(), REQUEST, NONCE, &oversized),
        Err(ProtocolError::Limit(_))
    ));
    assert!(matches!(
        decode_response(&manifest(), REQUEST, NONCE, b"\x01\0\0\0!"),
        Err(ProtocolError::Wire(_))
    ));
    let json = r#"{"request":{"window":3,"generation":7},"nonce":[42,42,42,42,42,42,42,42,42,42,42,42,42,42,42,42],"message":{"kind":"closed","released":true,"unexpected":1}}"#;
    let framed = [
        (json.len() as u32).to_le_bytes().as_slice(),
        json.as_bytes(),
    ]
    .concat();
    assert!(matches!(
        decode_response(&manifest(), REQUEST, NONCE, &framed),
        Err(ProtocolError::Wire(_))
    ));
    let mut excess =
        encode_response_for(&request(), &Response::new(Document::metadata("ok".into()))).unwrap();
    excess.push(1);
    assert!(matches!(
        decode_response(&manifest(), REQUEST, NONCE, &excess),
        Err(ProtocolError::State("data after close"))
    ));
}

#[test]
fn source_caps_and_utf8_ranges_are_validated_before_encoding() {
    let mut item = fixture();
    item.prefix = vec![0; MAX_INPUT_PREFIX + 1];
    assert!(matches!(
        encode_request(&manifest(), REQUEST, NONCE, &item),
        Err(ProtocolError::Limit("input prefix"))
    ));
    let mut item = fixture();
    item.assets.push(sample_asset("companion", 1));
    let mut manifest = manifest();
    manifest.capabilities.clear();
    assert!(matches!(
        encode_request(&manifest, REQUEST, NONCE, &item),
        Err(ProtocolError::Invalid("asset transfer capability"))
    ));
    let doc = Document::new(Content::Text {
        text: "é".into(),
        spans: vec![TextSpan {
            start: 1,
            end: 2,
            role: TextRole::Keyword,
        }],
    });
    assert!(matches!(
        encode_response_for(&request(), &Response::new(doc)),
        Err(ProtocolError::Invalid("span UTF-8 range"))
    ));
    let display = Document::text("é".repeat(super::super::MAX_DISPLAY_BYTES)).display_text();
    assert!(
        display.len() <= super::super::MAX_DISPLAY_BYTES
            && display.ends_with("[Preview truncated]")
    );
}
