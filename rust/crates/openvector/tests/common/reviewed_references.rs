#![allow(dead_code)]
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{borrow::Borrow, sync::LazyLock};

static REFERENCES: LazyLock<Value> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../reviewed-references.json")).unwrap()
});

pub fn compare_bytes(id: &str, field: &str, actual: &[u8], compare_capture: impl FnOnce(&[u8])) {
    if let Some(expected) = REFERENCES[id][field].as_str() {
        assert_digest(id, field, actual, expected);
    } else {
        compare_capture(actual);
    }
}

fn assert_digest(id: &str, field: &str, bytes: &[u8], expected: &str) {
    assert_eq!(format!("{:x}", Sha256::digest(bytes)), expected, "{id}/{field}");
}

pub fn compare_json_or_capture<T: Borrow<Value>>(
    id: &str,
    field: &str,
    value: impl FnOnce() -> T,
    compare_capture: impl FnOnce(),
) {
    if let Some(expected) = REFERENCES[id][field].as_str() {
        assert_digest(id, field, &serde_json::to_vec(value().borrow()).unwrap(), expected);
    } else {
        compare_capture();
    }
}
