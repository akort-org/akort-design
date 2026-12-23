//! Which adapter an exact test runs on; the unit tests of the final pass include this file too.

/// Vulkan driver files and what wgpu calls the driver behind them.
const DRIVERS: [(&str, &str); 3] = [
    ("nvidia_icd", "nvidia"),
    ("radeon_icd", "radv"),
    ("lvp_icd", "llvmpipe"),
];

/// Driver files the caller chose; the loader prefers `VK_DRIVER_FILES`.
fn chosen_drivers() -> Option<String> {
    ["VK_DRIVER_FILES", "VK_ICD_FILENAMES"]
        .into_iter()
        .find_map(|name| std::env::var(name).ok())
        .filter(|files| !files.is_empty())
}

/// False after a visible notice when no GPU was asked for; panics when the chosen one is missing.
pub fn check(test: &str, found: Option<&wgpu::AdapterInfo>) -> bool {
    let chosen = chosen_drivers();
    let required = std::env::var("AKORT_REQUIRE_GPU").is_ok_and(|value| value == "1");
    let line = match found {
        Some(info) => {
            let (name, driver) = (&info.name, &info.driver);
            let files = chosen.as_deref().unwrap_or_default();
            let mut wanted = DRIVERS.iter().filter(|(file, _)| files.contains(file));
            let matches = wanted.clone().next().is_none()
                || wanted.any(|(_, wanted)| driver.to_lowercase().contains(wanted));
            assert!(matches, "{test}: chose {files} but got `{name}` ({driver})");
            format!("{test}: `{name}` ({driver})\n")
        }
        None => {
            assert!(chosen.is_none(), "{test}: no adapter behind {chosen:?}");
            assert!(!required, "{test}: AKORT_REQUIRE_GPU=1 but no adapter");
            format!("SKIP {test}: no GPU adapter\n")
        }
    };
    // Past libtest's output capture, so that the line is visible for passing tests too.
    std::io::Write::write_all(&mut std::io::stderr(), line.as_bytes()).expect("write to stderr");
    found.is_some()
}
