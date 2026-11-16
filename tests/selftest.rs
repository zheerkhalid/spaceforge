//! End-to-end test on a generated folder tree.
//!
//! Everything it touches is created by the test itself in a temp folder,
//! which is removed again.

#[test]
fn generated_tree_scan_delete_snapshot_export() {
    match spaceforge::selftest::run() {
        Ok(log) => {
            for line in &log {
                println!("{line}");
            }
            assert!(log.len() >= 12, "every stage ran: {log:#?}");
        }
        Err(e) => panic!("{e}"),
    }
    let leftover = std::env::temp_dir().join(format!("spaceforge-selftest-{}", std::process::id()));
    assert!(!leftover.exists());
}
