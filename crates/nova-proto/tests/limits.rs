use nova_proto::*;
use std::collections::BTreeMap;

fn policy() -> NodeLimits {
    NodeLimits {
        default_timeout_secs: 60,
        max_timeout_secs: 600,
        default_max_output_bytes: 1000,
        max_output_bytes: 10_000,
    }
}

fn req(timeout: Option<u64>, out: Option<u64>) -> ExecRequest {
    ExecRequest {
        command: ExecCommand::Shell { line: "x".into() },
        cwd: None,
        env: BTreeMap::new(),
        stdin: false,
        timeout_secs: timeout,
        max_output_bytes: out,
    }
}

// --- timeout_secs ---

#[test]
fn timeout_absent_means_node_default() {
    let l = req(None, Some(5)).resolve_limits(&policy()).unwrap();
    assert_eq!(l.timeout_secs, 60);
}

#[test]
fn timeout_zero_is_invalid() {
    let e = req(Some(0), None).resolve_limits(&policy()).unwrap_err();
    assert_eq!(e, LimitError::Zero("timeout_secs"));
    assert!(e.to_string().contains("timeout_secs"));
    assert_eq!(e.code(), ErrorCode::Invalid);
}

#[test]
fn timeout_requested_is_kept_and_clamped_to_ceiling() {
    assert_eq!(
        req(Some(5), None)
            .resolve_limits(&policy())
            .unwrap()
            .timeout_secs,
        5
    );
    assert_eq!(
        req(Some(600), None)
            .resolve_limits(&policy())
            .unwrap()
            .timeout_secs,
        600
    );
    assert_eq!(
        req(Some(601), None)
            .resolve_limits(&policy())
            .unwrap()
            .timeout_secs,
        600
    );
    assert_eq!(
        req(Some(u64::MAX), None)
            .resolve_limits(&policy())
            .unwrap()
            .timeout_secs,
        600
    );
}

// --- max_output_bytes ---

#[test]
fn max_output_absent_means_node_default() {
    let l = req(Some(5), None).resolve_limits(&policy()).unwrap();
    assert_eq!(l.max_output_bytes, 1000);
}

#[test]
fn max_output_zero_is_invalid() {
    let e = req(None, Some(0)).resolve_limits(&policy()).unwrap_err();
    assert_eq!(e, LimitError::Zero("max_output_bytes"));
    assert_eq!(e.code(), ErrorCode::Invalid);
}

#[test]
fn max_output_requested_is_kept_and_clamped_to_ceiling() {
    assert_eq!(
        req(None, Some(10))
            .resolve_limits(&policy())
            .unwrap()
            .max_output_bytes,
        10
    );
    assert_eq!(
        req(None, Some(10_001))
            .resolve_limits(&policy())
            .unwrap()
            .max_output_bytes,
        10_000
    );
}

// --- positive control: a misspelled limit key is ignored, never "unlimited" ---

#[test]
fn misspelled_limit_keys_get_default_and_ceiling() {
    let s = r#"{"v":1,"id":"A","node":"n","type":"exec.request","ref":null,"payload":{"command":{"kind":"shell","line":"x"},"cwd":null,"env":{},"stdin":false,"timeout_sec":0,"max_output":0}}"#;
    let Message::ExecRequest(r) = decode_frame(s).unwrap().message else {
        panic!()
    };
    let l = r.resolve_limits(&policy()).unwrap();
    assert_eq!((l.timeout_secs, l.max_output_bytes), (60, 1000));
    // a node whose default exceeds its ceiling still never exceeds the ceiling
    let p = NodeLimits {
        default_timeout_secs: 9999,
        default_max_output_bytes: 99_999,
        ..policy()
    };
    let l = r.resolve_limits(&p).unwrap();
    assert_eq!((l.timeout_secs, l.max_output_bytes), (600, 10_000));
}

#[test]
fn explicit_null_limits_are_absent() {
    let s = r#"{"v":1,"id":"A","node":"n","type":"exec.request","ref":null,"payload":{"command":{"kind":"shell","line":"x"},"cwd":null,"env":{},"stdin":false,"timeout_secs":null,"max_output_bytes":null}}"#;
    let Message::ExecRequest(r) = decode_frame(s).unwrap().message else {
        panic!()
    };
    let l = r.resolve_limits(&policy()).unwrap();
    assert_eq!((l.timeout_secs, l.max_output_bytes), (60, 1000));
}

#[test]
fn invalid_node_policy_is_refused() {
    for p in [
        NodeLimits {
            default_timeout_secs: 0,
            ..policy()
        },
        NodeLimits {
            max_timeout_secs: 0,
            ..policy()
        },
        NodeLimits {
            default_max_output_bytes: 0,
            ..policy()
        },
        NodeLimits {
            max_output_bytes: 0,
            ..policy()
        },
    ] {
        assert!(matches!(
            req(Some(1), Some(1)).resolve_limits(&p),
            Err(LimitError::ZeroPolicy(_))
        ));
    }
}
