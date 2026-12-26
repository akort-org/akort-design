//! How a test says that it checks nothing here, so that it does not look like one that passed.
#![allow(dead_code, reason = "each test binary uses a part of it")]

/// Writes past libtest's output capture, so that the line is visible for passing tests too.
pub fn notice(line: &str) {
    let line = format!("{line}\n");
    std::io::Write::write_all(&mut std::io::stderr(), line.as_bytes()).expect("write to stderr");
}

/// Tells why `test` has no GPU to run on; panics instead when `AKORT_REQUIRE_GPU=1`.
pub fn without_gpu(test: &str, reason: &str) {
    let required = std::env::var("AKORT_REQUIRE_GPU").is_ok_and(|value| value == "1");
    assert!(
        !required,
        "AKORT_REQUIRE_GPU=1 but {test} has none: {reason}"
    );
    notice(&format!("SKIP {test}: {reason}"));
}
