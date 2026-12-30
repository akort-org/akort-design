//! Runs the `akort-design` commands of the README, in its order, on small files and the CPU.

use std::path::Path;
use std::process::{Command, Stdio};

use tempfile::TempDir;

use crate::{markdown, read_repo};

const DESIGN: &str = "design \"D\" version=1 {\n  artboard \"One\" id=\"1:2\" w=40 h=30 fill=#0f172a\n  artboard \"Two\" id=\"1:3\" w=20 h=20 fill=#dc2626\n}\n";
const PARITY: &str = "[[targets]]\nname = \"one\"\nsource = \"design.fig\"\nnode_id = \"1:2\"\ntarget_png = \"one.png\"\n";
/// `mcp` serves until its input ends, which here is at once.
const COMMANDS: [&str; 6] = ["render", "import", "build", "inspect-at", "diff", "parity"];

fn run(dir: &Path, args: &[&str]) {
    let out = Command::new(env!("CARGO_BIN_EXE_akort-design"))
        .args(args)
        .current_dir(dir)
        .stdin(Stdio::null())
        .output()
        .expect("run akort-design");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "akort-design {args:?}: {stderr}");
}

fn on_the_cpu(line: &str) -> Vec<&str> {
    let mut args: Vec<&str> = line.split_whitespace().skip(1).collect();
    if let Some(at) = args.iter().position(|arg| *arg == "--backend") {
        args[at + 1] = "cpu";
    } else if ["render", "inspect-at", "diff"].contains(&args[0]) {
        args.extend(["--backend", "cpu"]);
    }
    args
}

#[test]
fn the_commands_of_the_readme_run() {
    let readme = markdown::parse(&read_repo("README.md"));
    let dir = TempDir::new().expect("tempdir");
    let write = |name: &str, text: &str| {
        std::fs::write(dir.path().join(name), text).expect("write");
    };
    let library = readme.fences.iter().find(|fence| fence.lang() == "rust");
    let card = library.and_then(|fence| fence.body.split("r#\"").nth(1)?.split("\"#;").next());
    write("card.akd", card.expect("SOURCE of the library example"));
    write("design.akd", DESIGN);
    write("head.akd", &DESIGN.replace("#0f172a", "#0f172b"));
    write("parity.toml", PARITY);
    std::fs::create_dir(dir.path().join("fonts")).expect("fonts");
    run(dir.path(), &["build", "design.akd", "-o", "design.fig"]);
    run(dir.path(), &["build", "design.akd", "-o", "base.fig"]);
    run(dir.path(), &["build", "head.akd", "-o", "head.fig"]);
    let one = "render design.fig --node 1:2 --backend cpu -o one.png";
    run(dir.path(), &one.split(' ').collect::<Vec<_>>());

    let shell = readme.fences.iter().filter(|fence| fence.lang() == "bash");
    let lines: Vec<&str> = shell
        .flat_map(|fence| fence.body.lines())
        .filter(|line| line.starts_with("akort-design "))
        .collect();
    for command in COMMANDS {
        let named = lines
            .iter()
            .any(|line| line.split(' ').any(|word| word == command));
        assert!(named, "no `{command}` in the README");
    }
    for line in lines {
        run(dir.path(), &on_the_cpu(line));
    }
    let bytes = |name: &str| std::fs::read(dir.path().join(name)).expect("read");
    assert_eq!(bytes("rebuilt.fig"), bytes("design.fig"));
}
