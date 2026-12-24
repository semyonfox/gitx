use serde_json::json;

use super::{Lock, allows};

#[test]
fn platform_lists_follow_npms_rules() {
    assert!(allows(None, "linux"));
    assert!(allows(Some(&json!(["linux", "darwin"])), "linux"));
    assert!(!allows(Some(&json!(["darwin"])), "linux"));
    assert!(allows(Some(&json!(["!win32"])), "linux"));
    assert!(!allows(Some(&json!(["!linux"])), "linux"));
}

#[test]
fn a_dependency_without_a_checkable_file_is_refused() {
    let hash = crate::tool::files::sri_from_digest(&format!("sha512:{}", "ab".repeat(64)));
    for entry in [
        json!({"version": "1.0.0", "resolved": "git+ssh://git@example.test/a.git#abc"}),
        json!({"version": "1.0.0", "resolved": "https://example.test/a.tgz"}),
        json!({"version": "1.0.0", "resolved": "https://example.test/a.tgz", "integrity": "sha1-AAAA"}),
    ] {
        let lock = Lock {
            body: json!({"packages": {"": {"dependencies": {"a": "1"}}, "node_modules/a": entry}}),
        };
        assert!(lock.for_this_computer().is_err());
    }
    let good =
        json!({"version": "1.0.0", "resolved": "https://example.test/a.tgz", "integrity": hash});
    let mut elsewhere = good.clone();
    elsewhere["optional"] = json!(true);
    let mut only_there = elsewhere.clone();
    only_there["cpu"] = json!(["wasm32"]);
    only_there["dependencies"] = json!({"c": "1"});
    let lock = Lock {
        body: json!({"packages": {
            "": {"dependencies": {"a": "1"}, "optionalDependencies": {"b": "1"}},
            "node_modules/a": good, "node_modules/b": only_there, "node_modules/c": elsewhere,
        }}),
    };
    let names: Vec<_> = lock
        .for_this_computer()
        .unwrap()
        .into_iter()
        .map(|entry| entry.name)
        .collect();
    assert_eq!(names, ["a"], "nothing else is unpacked on this computer");
    assert!(
        !lock
            .canonical("tool", "1.0.0")
            .unwrap()
            .contains("example.test")
    );
}
