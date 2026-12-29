//! The commands with `.akd` files.

use tempfile::TempDir;

use crate::{run_akort, run_akort_ok};

const CARD: &str = "design \"Card\" version=1 {\n  artboard \"Card\" id=\"card\" w=80 h=40 fill=#ffffff {\n    rect \"Dot\" id=\"dot\" x=8 y=8 w=20 h=20 fill=#2563eb\n  }\n}\n";

#[test]
fn every_command_takes_akd_and_import_writes_it() {
    let dir = TempDir::new().expect("tempdir");
    let root = dir.path().to_str().expect("utf-8 path").to_owned();
    let at = |name: &str| format!("{root}/{name}");
    std::fs::write(at("card.akd"), CARD).expect("write");
    let (card, png, fig) = (at("card.akd"), at("card.png"), at("card.fig"));

    run_akort_ok(&["check", &card]);
    run_akort_ok(&["lint", &card]);
    run_akort_ok(&["fmt", &card]);
    run_akort_ok(&[
        "render",
        &card,
        "--node",
        "card",
        "--backend",
        "cpu",
        "-o",
        &png,
    ]);
    let inspected = run_akort_ok(&[
        "inspect-at",
        &card,
        "--node",
        "card",
        "--x",
        "12",
        "--y",
        "12",
        "--backend",
        "cpu",
    ]);
    assert!(
        inspected.stdout.contains("card.akd:3:"),
        "{}",
        inspected.stdout
    );
    run_akort_ok(&["diff", &card, &card]);
    run_akort_ok(&["build", &card, "-o", &fig]);
    let text = run_akort_ok(&["vcs", "textconv", &card]);
    assert!(text.stdout.contains("Dot"), "{}", text.stdout);

    let out = at("out");
    run_akort_ok(&["import", &fig, "-o", &format!("{out}/new.akd")]);
    run_akort_ok(&["import", &fig, "-o", &format!("{out}/plain")]);
    run_akort_ok(&["import", &fig, "-o", &format!("{out}/old.akdesign")]);
    for name in ["new.akd", "plain.akd", "old.akdesign"] {
        assert!(dir.path().join("out").join(name).is_file(), "{name}");
    }
    assert!(!dir.path().join("out/old.akd").exists());

    std::fs::write(at("card.akdesign"), CARD).expect("write");
    let clash = run_akort(&["check", &card]);
    assert!(!clash.status.success());
    assert!(
        clash.stderr.contains("name the same source"),
        "{}",
        clash.stderr
    );
}
