//! `sync-back` of a `.fig` that is older than an `extract`.

use tempfile::TempDir;

use crate::run_akort_ok;

const CARD: &str = "design \"Card\" version=1 {\n  component \"Button\" id=\"btn\" w=80 h=24 fill=#2563eb {\n    text \"Go\" id=\"btn.t\" fill=#ffffff\n  }\n  artboard \"Card\" id=\"card\" x=200 w=200 h=100 fill=#ffffff {\n    text \"Title\" id=\"card.title\" fill=#111827\n    instance \"btn\" id=\"card.go\" y=20\n  }\n}\n";

#[test]
fn an_older_fig_syncs_after_an_extract() {
    let dir = TempDir::new().expect("tempdir");
    let root = dir.path().to_str().expect("utf-8 path").to_owned();
    std::fs::write(dir.path().join("card.akd"), CARD).expect("write");
    let (card, fig) = (format!("{root}/card.akd"), format!("{root}/old.fig"));
    let project = format!("{root}/proj");
    run_akort_ok(&["build", &card, "-o", &fig]);
    run_akort_ok(&["import", &fig, "--split", "-o", &project]);
    std::fs::copy(&fig, format!("{project}/old.fig")).expect("copy");
    let screen = dir.path().join("proj/screens/card.akd");
    let before = std::fs::read_to_string(&screen).expect("read");

    let to = "components/title.akd";
    run_akort_ok(&["--root", &project, "extract", "card.title", "--to", to]);
    let synced = run_akort_ok(&["--root", &project, "sync-back", "old.fig"]);
    assert!(synced.stdout.contains("deletes=1"), "{}", synced.stdout);
    assert_eq!(std::fs::read_to_string(&screen).expect("read"), before);
    assert!(!dir.path().join("proj").join(to).exists());
    run_akort_ok(&["--root", &project, "check", "pages/page-1.akd"]);
}
