#!/usr/bin/env python3
"""Update and validate akort-design packaging manifests deterministically."""

from __future__ import annotations

import argparse
import os
import re
import shutil
import sys
import tempfile
import tomllib
from pathlib import Path
from typing import Callable

ZERO_SHA256, ZERO_SHA512 = "0" * 64, "0" * 128
NIX_FAKE_HASH = "sha256-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA="
VERSION_RE = re.compile(r"^\d+\.\d+\.\d+$")
SHA256_RE, SHA512_RE = re.compile(r"^[0-9a-f]{64}$"), re.compile(r"^[0-9a-f]{128}$")
NIX_SRI_RE = re.compile(r"^sha256-[A-Za-z0-9+/]{43}=$")
SHA256SUM_LINE_RE = re.compile(r"^([0-9a-f]{64})  ([^\s/]+)$")

CHANNELS = ("homebrew", "aur", "aur-bin", "nix", "gentoo", "rpm", "alpine", "void")
HOMEBREW_TARGETS = (
    "aarch64-apple-darwin",
    "x86_64-apple-darwin",
    "aarch64-unknown-linux-gnu",
    "x86_64-unknown-linux-gnu",
)
AUR_BIN_ARCHES = (("x86_64", "x86_64-unknown-linux-gnu"), ("aarch64", "aarch64-unknown-linux-gnu"))
CRATES_IO_SOURCE = "registry+https://github.com/rust-lang/crates.io-index"

VER, HEX64 = r"(\d+\.\d+\.\d+)", r"([0-9a-f]{64})"
AUR_SRC_RE = rf"^(\tsource = )(?:(akort-design-){VER}(\.tar\.gz::))?(https://github\.com/akort-org/akort-design/archive/refs/tags/v){VER}(\.tar\.gz)$"
ALPINE_SUM_RE = rf'^((?:sha512sums=")?)([0-9a-f]{{128}})(  akort-design-){VER}(\.tar\.gz"?)$'
NIX_VER_RE = rf'^(\s*version\s*=\s*"){VER}(";\s*)$'
NIX_SRC_HASH_RE = r'^(\s*hash\s*=\s*")(sha256-[A-Za-z0-9+/=]+)(";\s*)$'
NIX_CARGO_HASH_RE = r'^(\s*cargoHash\s*=\s*")(sha256-[A-Za-z0-9+/=]+)(";\s*)$'
CRATES_RE = r'^(CRATES="\n)(.*?)(\n")$'


class PackagingError(RuntimeError):
    """Raised on any manifest, pattern, or input validation error."""


def fail(msg: str) -> None:
    raise PackagingError(msg)

def validate_version(value: str, label: str = "version") -> str:
    if not VERSION_RE.fullmatch(value):
        fail(f"{label}: invalid semver {value!r} (expected X.Y.Z)")
    return value

def validate_hex(value: str, pattern: re.Pattern[str], length: int, label: str) -> str:
    if not pattern.fullmatch(value):
        fail(f"{label}: invalid {length}-char lowercase hex {value!r}")
    return value

def validate_channels(selected: list[str] | None) -> set[str]:
    if not selected:
        return set(CHANNELS)
    unknown = [c for c in selected if c not in CHANNELS]
    if unknown:
        fail(f"--channel: unknown channel(s) {', '.join(unknown)} (valid: {', '.join(CHANNELS)})")
    return set(selected)

def atomic_write(path: Path, content: str) -> None:
    if path.exists() and path.read_text(encoding="utf-8") == content:
        return
    mode = path.stat().st_mode & 0o777 if path.exists() else 0o644
    fd, tmp_name = tempfile.mkstemp(dir=path.parent, prefix=f".{path.name}.", suffix=".tmp")
    tmp_path = Path(tmp_name)
    try:
        with os.fdopen(fd, "w", encoding="utf-8", newline="\n") as fh:
            fh.write(content)
            fh.flush()
            os.fsync(fh.fileno())
        os.chmod(tmp_path, mode)
        os.replace(tmp_path, path)
    except BaseException:
        tmp_path.unlink(missing_ok=True)
        raise

def match_once(text: str, pattern: str, path: str, field: str, flags: int = re.MULTILINE) -> re.Match[str]:
    matches = list(re.finditer(pattern, text, flags))
    if len(matches) != 1:
        fail(f"{path}: {field}: expected 1 match, found {len(matches)}")
    return matches[0]

def sub_once(text: str, pattern: str, repl: Callable[[re.Match[str]], str], path: str, field: str, flags: int = re.MULTILINE) -> str:
    m = match_once(text, pattern, path, field, flags)
    return text[: m.start()] + repl(m) + text[m.end() :]

def read_text(root: Path, rel: str) -> str:
    path = root / rel
    if not path.is_file():
        fail(f"{rel}: missing required manifest")
    return path.read_text(encoding="utf-8")

def cargo_version(root: Path) -> str:
    ver = tomllib.loads(read_text(root, "Cargo.toml")).get("package", {}).get("version")
    if not isinstance(ver, str):
        fail("Cargo.toml: package.version missing")
    return validate_version(ver, "Cargo.toml: package.version")

def cargo_lock_crates(root: Path) -> list[str]:
    pkgs = tomllib.loads(read_text(root, "Cargo.lock")).get("package")
    if not isinstance(pkgs, list):
        fail("Cargo.lock: package table missing")
    return sorted(f"{p['name']}@{p['version']}" for p in pkgs if isinstance(p, dict) and p.get("source") == CRATES_IO_SOURCE)

def find_gentoo_ebuild(root: Path) -> Path:
    matches = sorted((root / "packaging/gentoo").glob("akort-design-*.ebuild"))
    if len(matches) != 1:
        fail(f"packaging/gentoo: ebuild: expected 1 akort-design-*.ebuild, found {len(matches)}")
    return matches[0]

def target_asset(version: str, target: str) -> str:
    return f"akort-design-v{version}-{target}.tar.gz"

def hb_target_re(target: str) -> str:
    return (
        r'(url\s+"https://github\.com/akort-org/akort-design/releases/download/v)'
        rf'{VER}(/akort-design-v){VER}(-{re.escape(target)}\.tar\.gz"\n\s+sha256\s+"){HEX64}(")'
    )

def aur_bin_src_re(arch: str, target: str) -> str:
    return (
        rf"^(\tsource_{arch} = )(?:(akort-design-v){VER}(-{re.escape(target)}\.tar\.gz::))?"
        rf"(https://github\.com/akort-org/akort-design/releases/download/v){VER}(/akort-design-v){VER}(-{re.escape(target)}\.tar\.gz)$"
    )

def parse_sha256sums(path: Path, version: str) -> dict[str, str]:
    if not path.is_file():
        fail(f"{path}: SHA256SUMS file does not exist")
    sums: dict[str, str] = {}
    for lineno, raw in enumerate(path.read_text(encoding="utf-8").splitlines(), 1):
        if not raw.strip():
            continue
        m = SHA256SUM_LINE_RE.fullmatch(raw)
        if not m:
            fail(f"{path}:{lineno}: malformed SHA256SUMS entry {raw!r}")
        if m.group(2) in sums:
            fail(f"{path}:{lineno}: duplicate entry for {m.group(2)!r}")
        sums[m.group(2)] = m.group(1)
    if not sums:
        fail(f"{path}: SHA256SUMS file is empty")
    for target in HOMEBREW_TARGETS:
        if target_asset(version, target) not in sums:
            fail(f"{path}: missing checksum entry for {target_asset(version, target)}")
    return sums


def update_manifests(root: Path, version: str, sums: dict[str, str], source_sha256: str, source_sha512: str | None) -> list[str]:
    validate_version(version, "--version")
    validate_hex(source_sha256, SHA256_RE, 64, "--source-sha256")
    warnings: list[str] = []
    pending: list[tuple[Path, str]] = []

    def stage(path: Path, content: str) -> None:
        pending.append((path, content))

    if source_sha512 is None:
        alpine_sha512 = ZERO_SHA512
        warnings.append("WARNING: --source-sha512 omitted; wrote 128-zero placeholder in packaging/alpine/APKBUILD")
    else:
        alpine_sha512 = validate_hex(source_sha512, SHA512_RE, 128, "--source-sha512")

    def bump(rel_p: str, v_re: str, r_re: str, reset: str, v_name: str, r_name: str) -> str:
        t = read_text(root, rel_p)
        old = match_once(t, v_re, rel_p, v_name).group(2)
        t = sub_once(t, v_re, lambda m: f"{m.group(1)}{version}", rel_p, v_name)
        if old != version:
            t = sub_once(t, r_re, lambda m: f"{m.group(1)}{reset}{m.group(3) if m.lastindex and m.lastindex >= 3 and m.group(3) else ''}", rel_p, r_name)
        return t

    rel = "packaging/homebrew/akort-design.rb"
    text = read_text(root, rel)
    for target in HOMEBREW_TARGETS:
        d = sums[target_asset(version, target)]
        text = sub_once(text, hb_target_re(target), lambda m, d=d: f"{m.group(1)}{version}{m.group(3)}{version}{m.group(5)}{d}{m.group(7)}", rel, f"url+sha256[{target}]")
    stage(root / rel, text)

    rel = "packaging/nix/package.nix"
    text = read_text(root, rel)
    old_nix = match_once(text, NIX_VER_RE, rel, "version").group(2)
    text = sub_once(text, NIX_VER_RE, lambda m: f"{m.group(1)}{version}{m.group(3)}", rel, "version")
    if old_nix != version:
        text = sub_once(text, NIX_SRC_HASH_RE, lambda m: f"{m.group(1)}{NIX_FAKE_HASH}{m.group(3)}", rel, "src.hash")
        text = sub_once(text, NIX_CARGO_HASH_RE, lambda m: f"{m.group(1)}{NIX_FAKE_HASH}{m.group(3)}", rel, "cargoHash")
        warnings.append(
            f"WARNING: {rel}: version changed ({old_nix} -> {version}); reset hash and cargoHash to {NIX_FAKE_HASH}. "
            f"Fill with nix-prefetch-url --unpack https://github.com/akort-org/akort-design/archive/refs/tags/v{version}.tar.gz and nix build."
        )
    stage(root / rel, text)

    old_eb = find_gentoo_ebuild(root)
    crates_body = "\n".join(f"\t{c}" for c in cargo_lock_crates(root))
    text = sub_once(old_eb.read_text(encoding="utf-8"), CRATES_RE, lambda m: f"{m.group(1)}{crates_body}{m.group(3)}", str(old_eb.relative_to(root)), "CRATES", re.MULTILINE | re.DOTALL)
    new_eb = root / f"packaging/gentoo/akort-design-{version}.ebuild"
    stage(new_eb, text)

    rel = "packaging/aur/akort-design/PKGBUILD"
    text = bump(rel, rf"^(pkgver=){VER}$", r"^(pkgrel=)(\d+)$", "1", "pkgver", "pkgrel")
    stage(root / rel, sub_once(text, rf"^(sha256sums=\('){HEX64}('\))$", lambda m: f"{m.group(1)}{source_sha256}{m.group(3)}", rel, "sha256sums"))

    rel = "packaging/aur/akort-design/.SRCINFO"
    text = bump(rel, rf"^(\tpkgver = ){VER}$", r"^(\tpkgrel = )(\d+)$", "1", "pkgver", "pkgrel")
    text = sub_once(text, AUR_SRC_RE, lambda m: f"{m.group(1)}{(m.group(2) + version + m.group(4)) if m.group(2) else ''}{m.group(5)}{version}{m.group(7)}", rel, "source")
    stage(root / rel, sub_once(text, rf"^(\tsha256sums = ){HEX64}$", lambda m: f"{m.group(1)}{source_sha256}", rel, "sha256sums"))

    rel = "packaging/aur/akort-design-bin/PKGBUILD"
    text = bump(rel, rf"^(pkgver=){VER}$", r"^(pkgrel=)(\d+)$", "1", "pkgver", "pkgrel")
    for arch, target in AUR_BIN_ARCHES:
        d = sums[target_asset(version, target)]
        text = sub_once(text, rf"^(sha256sums_{arch}=\('){HEX64}('\))$", lambda m, d=d: f"{m.group(1)}{d}{m.group(3)}", rel, f"sha256sums_{arch}")
    stage(root / rel, text)

    rel = "packaging/aur/akort-design-bin/.SRCINFO"
    text = bump(rel, rf"^(\tpkgver = ){VER}$", r"^(\tpkgrel = )(\d+)$", "1", "pkgver", "pkgrel")
    for arch, target in AUR_BIN_ARCHES:
        d = sums[target_asset(version, target)]
        text = sub_once(text, aur_bin_src_re(arch, target), lambda m: f"{m.group(1)}{(m.group(2) + version + m.group(4)) if m.group(2) else ''}{m.group(5)}{version}{m.group(7)}{version}{m.group(9)}", rel, f"source_{arch}")
        text = sub_once(text, rf"^(\tsha256sums_{arch} = ){HEX64}$", lambda m, d=d: f"{m.group(1)}{d}", rel, f"sha256sums_{arch}")
    stage(root / rel, text)

    rel = "packaging/rpm/akort-design.spec"
    stage(root / rel, bump(rel, rf"^(Version:\s+){VER}$", r"^(Release:\s+)(\d+)(%\{\?dist\})?$", "1", "Version", "Release"))
    rel = "packaging/alpine/APKBUILD"
    text = bump(rel, rf"^(pkgver=){VER}$", r"^(pkgrel=)(\d+)$", "0", "pkgver", "pkgrel")
    stage(root / rel, sub_once(text, ALPINE_SUM_RE, lambda m: f"{m.group(1)}{alpine_sha512}{m.group(3)}{version}{m.group(5)}", rel, "sha512sums"))
    rel = "packaging/void/template"
    text = bump(rel, rf"^(version=){VER}$", r"^(revision=)(\d+)$", "1", "version", "revision")
    stage(root / rel, sub_once(text, rf"^(checksum=){HEX64}$", lambda m: f"{m.group(1)}{source_sha256}", rel, "checksum"))
    # Every manifest is validated above before the first one is written.
    for path, content in pending:
        atomic_write(path, content)
    if old_eb != new_eb:
        old_eb.unlink()
    return warnings


def check_manifests(root: Path, release: bool = False, channels: set[str] | None = None) -> tuple[list[str], list[str]]:
    active = set(CHANNELS) if channels is None else channels
    errors, placeholders = [], []
    expected = cargo_version(root)
    src_sha256s: dict[str, str] = {}
    pkgrels: dict[str, dict[str, str]] = {}
    bin_sums: dict[str, dict[str, str]] = {"x86_64": {}, "aarch64": {}}

    def expect_ver(actual: str, where: str) -> None:
        if actual != expected:
            errors.append(f"{where}: version {actual!r} != Cargo.toml {expected!r}")

    def check_ph(val: str, zero: str, where: str) -> None:
        if val == zero:
            placeholders.append(f"{where}: placeholder checksum ({val})")

    if "homebrew" in active:
        rel, text = "packaging/homebrew/akort-design.rb", read_text(root, "packaging/homebrew/akort-design.rb")
        for target in HOMEBREW_TARGETS:
            m = match_once(text, hb_target_re(target), rel, f"url+sha256[{target}]")
            expect_ver(m.group(2), f"{rel}:url_tag[{target}]")
            expect_ver(m.group(4), f"{rel}:url_asset[{target}]")
            check_ph(m.group(6), ZERO_SHA256, f"{rel}:sha256[{target}]")
            for arch, bt in AUR_BIN_ARCHES:
                if target == bt:
                    bin_sums[arch][f"{rel}[{target}]"] = m.group(6)
    if "nix" in active:
        rel, text = "packaging/nix/package.nix", read_text(root, "packaging/nix/package.nix")
        expect_ver(match_once(text, NIX_VER_RE, rel, "version").group(2), f"{rel}:version")
        for field, pat in (("src.hash", NIX_SRC_HASH_RE), ("cargoHash", NIX_CARGO_HASH_RE)):
            val = match_once(text, pat, rel, field).group(2)
            if not NIX_SRI_RE.fullmatch(val):
                errors.append(f"{rel}:{field}: invalid Nix SRI sha256 {val!r}")
            check_ph(val, NIX_FAKE_HASH, f"{rel}:{field}")
        flake = read_text(root, "flake.nix")
        match_once(flake, r"builtins\.fromTOML\s+\(builtins\.readFile\s+\./Cargo\.toml\)", "flake.nix", "Cargo.toml version read")
        match_once(flake, r"lockFile\s*=\s*\./Cargo\.lock;", "flake.nix", "cargoLock.lockFile")
    if "gentoo" in active:
        eb = find_gentoo_ebuild(root)
        rel = str(eb.relative_to(root))
        em = re.fullmatch(rf"akort-design-{VER}\.ebuild", eb.name)
        if not em:
            fail(f"{rel}: invalid ebuild filename")
        expect_ver(em.group(1), f"{rel}:filename")
        raw = match_once(eb.read_text(encoding="utf-8"), CRATES_RE, rel, "CRATES", re.MULTILINE | re.DOTALL).group(2)
        eb_crates, lock_crates = [ln.strip() for ln in raw.splitlines() if ln.strip()], cargo_lock_crates(root)
        if eb_crates != lock_crates:
            errors.append(f"{rel}:CRATES: out of sync with Cargo.lock (ebuild={len(eb_crates)}, Cargo.lock={len(lock_crates)})")
    if "aur" in active:
        for rel, v_re, r_re, s_re in (
            ("packaging/aur/akort-design/PKGBUILD", rf"^(pkgver=){VER}$", r"^(pkgrel=)(\d+)$", rf"^(sha256sums=\('){HEX64}('\))$"),
            ("packaging/aur/akort-design/.SRCINFO", rf"^(\tpkgver = ){VER}$", r"^(\tpkgrel = )(\d+)$", rf"^(\tsha256sums = ){HEX64}$"),
        ):
            text = read_text(root, rel)
            expect_ver(match_once(text, v_re, rel, "pkgver").group(2), f"{rel}:pkgver")
            pkgrels.setdefault(str(Path(rel).parent), {})[rel] = match_once(text, r_re, rel, "pkgrel").group(2)
            if rel.endswith(".SRCINFO"):
                sm = match_once(text, AUR_SRC_RE, rel, "source")
                if sm.group(3):
                    expect_ver(sm.group(3), f"{rel}:source_filename")
                expect_ver(sm.group(6), f"{rel}:source_url")
            d = match_once(text, s_re, rel, "sha256sums").group(2)
            src_sha256s[rel] = d
            check_ph(d, ZERO_SHA256, f"{rel}:sha256sums")
    if "aur-bin" in active:
        for rel, v_re, r_re, fmt in (
            ("packaging/aur/akort-design-bin/PKGBUILD", rf"^(pkgver=){VER}$", r"^(pkgrel=)(\d+)$", r"^(sha256sums_{arch}=\(')([0-9a-f]{{64}})('\))$"),
            ("packaging/aur/akort-design-bin/.SRCINFO", rf"^(\tpkgver = ){VER}$", r"^(\tpkgrel = )(\d+)$", r"^(\tsha256sums_{arch} = )([0-9a-f]{{64}})$"),
        ):
            text = read_text(root, rel)
            expect_ver(match_once(text, v_re, rel, "pkgver").group(2), f"{rel}:pkgver")
            pkgrels.setdefault(str(Path(rel).parent), {})[rel] = match_once(text, r_re, rel, "pkgrel").group(2)
            for arch, target in AUR_BIN_ARCHES:
                if rel.endswith(".SRCINFO"):
                    sm = match_once(text, aur_bin_src_re(arch, target), rel, f"source_{arch}")
                    if sm.group(3):
                        expect_ver(sm.group(3), f"{rel}:source_{arch}_filename")
                    expect_ver(sm.group(6), f"{rel}:source_{arch}_tag")
                    expect_ver(sm.group(8), f"{rel}:source_{arch}_asset")
                d = match_once(text, fmt.format(arch=arch), rel, f"sha256sums_{arch}").group(2)
                bin_sums[arch][rel] = d
                check_ph(d, ZERO_SHA256, f"{rel}:sha256sums_{arch}")
    if "rpm" in active:
        rel, text = "packaging/rpm/akort-design.spec", read_text(root, "packaging/rpm/akort-design.spec")
        expect_ver(match_once(text, rf"^(Version:\s+){VER}$", rel, "Version").group(2), f"{rel}:Version")
        match_once(text, r"^(Release:\s+)(\d+)(%\{\?dist\})?$", rel, "Release")
    if "alpine" in active:
        rel, text = "packaging/alpine/APKBUILD", read_text(root, "packaging/alpine/APKBUILD")
        expect_ver(match_once(text, rf"^(pkgver=){VER}$", rel, "pkgver").group(2), f"{rel}:pkgver")
        match_once(text, r"^(pkgrel=)(\d+)$", rel, "pkgrel")
        am = match_once(text, ALPINE_SUM_RE, rel, "sha512sums")
        expect_ver(am.group(4), f"{rel}:sha512sums_asset")
        check_ph(am.group(2), ZERO_SHA512, f"{rel}:sha512sums")
    if "void" in active:
        rel, text = "packaging/void/template", read_text(root, "packaging/void/template")
        expect_ver(match_once(text, rf"^(version=){VER}$", rel, "version").group(2), f"{rel}:version")
        match_once(text, r"^(revision=)(\d+)$", rel, "revision")
        d = match_once(text, rf"^(checksum=){HEX64}$", rel, "checksum").group(2)
        src_sha256s[rel] = d
        check_ph(d, ZERO_SHA256, f"{rel}:checksum")

    for rels in pkgrels.values():
        if len(set(rels.values())) > 1:
            errors.append(f"pkgrel mismatch: {rels}")
    if len(set(src_sha256s.values())) > 1:
        errors.append(f"source sha256 mismatch across manifests: {src_sha256s}")
    for arch, target in AUR_BIN_ARCHES:
        if len(set(bin_sums[arch].values())) > 1:
            errors.append(f"binary sha256 mismatch for {target}: {bin_sums[arch]}")
    if release and placeholders:
        errors.extend(f"release mode rejects {p}" for p in placeholders)
    return errors, placeholders


def snapshot_tree(root: Path) -> dict[str, str]:
    snap = {str(p.relative_to(root)): p.read_text(encoding="utf-8") for p in sorted((root / "packaging").rglob("*")) if p.is_file()}
    snap["flake.nix"] = (root / "flake.nix").read_text(encoding="utf-8")
    return snap


def expect_error(fn: Callable[[], object], needle: str, label: str) -> None:
    try:
        fn()
    except PackagingError as exc:
        if needle not in str(exc):
            fail(f"self-test [{label}]: expected {needle!r}, got {str(exc)!r}")
        return
    fail(f"self-test [{label}]: expected PackagingError containing {needle!r}")


def run_self_test(repo_root: Path) -> None:
    ebuild = find_gentoo_ebuild(repo_root)
    files = (
        "Cargo.toml", "Cargo.lock", "flake.nix", "packaging/homebrew/akort-design.rb", "packaging/nix/package.nix",
        "packaging/aur/akort-design/PKGBUILD", "packaging/aur/akort-design/.SRCINFO",
        "packaging/aur/akort-design-bin/PKGBUILD", "packaging/aur/akort-design-bin/.SRCINFO",
        "packaging/rpm/akort-design.spec", "packaging/alpine/APKBUILD", "packaging/void/template",
        str(ebuild.relative_to(repo_root)),
    )
    with tempfile.TemporaryDirectory(prefix="akort-pkg-selftest-") as tmp:
        work = Path(tmp)
        for rel in files:
            src = repo_root / rel
            if not src.is_file():
                fail(f"self-test setup: missing {rel}")
            (work / rel).parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(src, work / rel)
        for rel, pat, repl in (
            ("packaging/aur/akort-design/PKGBUILD", r"^(pkgrel=)(\d+)$", r"\g<1>7"),
            ("packaging/aur/akort-design/.SRCINFO", r"^(\tpkgrel = )(\d+)$", r"\g<1>7"),
            ("packaging/aur/akort-design-bin/PKGBUILD", r"^(pkgrel=)(\d+)$", r"\g<1>5"),
            ("packaging/aur/akort-design-bin/.SRCINFO", r"^(\tpkgrel = )(\d+)$", r"\g<1>5"),
            ("packaging/rpm/akort-design.spec", r"^(Release:\s+)(\d+)", r"\g<1>4"),
            ("packaging/alpine/APKBUILD", r"^(pkgrel=)(\d+)$", r"\g<1>3"),
            ("packaging/void/template", r"^(revision=)(\d+)$", r"\g<1>2"),
        ):
            p = work / rel
            p.write_text(re.sub(pat, repl, p.read_text(encoding="utf-8"), flags=re.MULTILINE), encoding="utf-8")

        new_ver, src_sha256, src_sha512 = "2.3.4", "e" * 64, "f" * 128
        sums_file = work / "SHA256SUMS.txt"
        sums_lines = [f"{chr(ord('a') + i) * 64}  {target_asset(new_ver, t)}" for i, t in enumerate(HOMEBREW_TARGETS)]
        sums_file.write_text("\n".join(sums_lines) + "\n", encoding="utf-8")
        parsed = parse_sha256sums(sums_file, new_ver)

        warns = update_manifests(work, new_ver, parsed, src_sha256, None)
        if not any("--source-sha512" in w for w in warns) or not any("package.nix" in w for w in warns):
            fail(f"self-test [bump-warns]: expected sha512 and nix warnings, got {warns}")
        if (work / ebuild.relative_to(repo_root)).exists() or not (work / f"packaging/gentoo/akort-design-{new_ver}.ebuild").is_file():
            fail("self-test [gentoo-rename]: ebuild was not renamed")
        ct = work / "Cargo.toml"
        ct.write_text(re.sub(r'^(version = ")[^"]+(")$', rf"\g<1>{new_ver}\g<2>", ct.read_text(encoding="utf-8"), count=1, flags=re.MULTILINE), encoding="utf-8")
        for rel, needle in (
            ("packaging/aur/akort-design/PKGBUILD", "pkgrel=1"), ("packaging/aur/akort-design/.SRCINFO", "\tpkgrel = 1"),
            ("packaging/aur/akort-design-bin/PKGBUILD", "pkgrel=1"), ("packaging/aur/akort-design-bin/.SRCINFO", "\tpkgrel = 1"),
            ("packaging/rpm/akort-design.spec", "Release:        1"), ("packaging/alpine/APKBUILD", "pkgrel=0"),
            ("packaging/void/template", "revision=1"),
        ):
            if needle not in (work / rel).read_text(encoding="utf-8"):
                fail(f"self-test [reset]: expected {needle!r} in {rel}")

        for ch_set, label in (({"homebrew"}, "ch-hb"), ({"aur-bin"}, "ch-aur-bin"), ({"homebrew", "aur-bin"}, "ch-both")):
            errs, ph = check_manifests(work, release=True, channels=ch_set)
            if errs or ph:
                fail(f"self-test [{label}]: expected clean release check, got errs={errs}, ph={ph}")
        if len(check_manifests(work, release=True)[0]) != 3:
            fail("self-test [global-release-fail]: expected 3 placeholder errors (2 nix + 1 alpine)")
        expect_error(lambda: validate_channels(["bogus"]), "unknown channel", "bad-channel")

        srcinfo = work / "packaging/aur/akort-design-bin/.SRCINFO"
        good = srcinfo.read_text(encoding="utf-8")
        srcinfo.write_text(good.replace("\tpkgrel = 1", "\tpkgrel = 2"), encoding="utf-8")
        if not any("pkgrel mismatch" in e for e in check_manifests(work, channels={"aur-bin"})[0]):
            fail("self-test [pkgrel-mismatch]: PKGBUILD and .SRCINFO disagreement was accepted")
        srcinfo.write_text(good, encoding="utf-8")

        void = work / "packaging/void/template"
        good = void.read_text(encoding="utf-8")
        void.write_text(good.replace("checksum=", "checksums="), encoding="utf-8")
        before = snapshot_tree(work)
        expect_error(lambda: update_manifests(work, "2.3.5", {target_asset("2.3.5", x): "a" * 64 for x in HOMEBREW_TARGETS}, src_sha256, None), "checksum", "late-failure")
        if snapshot_tree(work) != before:
            fail("self-test [late-failure]: a failed update changed files")
        void.write_text(good, encoding="utf-8")

        update_manifests(work, new_ver, parsed, src_sha256, src_sha512)
        snap1 = snapshot_tree(work)
        if update_manifests(work, new_ver, parsed, src_sha256, src_sha512) or snapshot_tree(work) != snap1:
            fail("self-test [idempotent]: second run was not idempotent")

        void_p = work / "packaging/void/template"
        void_orig = void_p.read_text(encoding="utf-8")
        void_p.write_text(void_orig.replace(f"version={new_ver}", "version=0.9.0", 1), encoding="utf-8")
        if not any("packaging/void/template" in e for e in check_manifests(work)[0]):
            fail("self-test [stale]: expected stale version error for void")
        void_p.write_text(void_orig + "\nversion=2.3.4\n", encoding="utf-8")
        expect_error(lambda: check_manifests(work), "packaging/void/template: version", "dup-match")
        void_p.write_text(void_orig, encoding="utf-8")

        (work / "BAD.txt").write_text("malformed-line\n", encoding="utf-8")
        expect_error(lambda: parse_sha256sums(work / "BAD.txt", new_ver), "malformed", "malformed-sums")
        (work / "MISS.txt").write_text(sums_lines[0] + "\n", encoding="utf-8")
        expect_error(lambda: parse_sha256sums(work / "MISS.txt", new_ver), "missing checksum entry", "missing-sums")
        expect_error(lambda: update_manifests(work, "v2.3.4", parsed, src_sha256, src_sha512), "invalid semver", "bad-ver")
        expect_error(lambda: update_manifests(work, new_ver, parsed, "zz" * 32, src_sha512), "invalid 64-char", "bad-sha256")
        expect_error(lambda: update_manifests(work, new_ver, parsed, src_sha256, "abc"), "invalid 128-char", "bad-sha512")


def emit_check(root: Path, release: bool, channels: set[str]) -> int:
    errors, warnings = check_manifests(root, release=release, channels=channels)
    for w in warnings:
        print(f"WARNING: {w}", file=sys.stderr)
    if errors:
        for e in errors:
            print(f"ERROR: {e}", file=sys.stderr)
        return 1
    print(f"check: OK ({len(warnings)} placeholder warning(s))")
    return 0


def main(argv: list[str]) -> int:
    p = argparse.ArgumentParser(description="Update and verify akort-design packaging manifests.")
    p.add_argument("--version", help="Release version (X.Y.Z)")
    p.add_argument("--sha256sums", type=Path, help="Path to SHA256SUMS.txt")
    p.add_argument("--source-sha256", help="64-char lowercase hex SHA-256 of source tarball")
    p.add_argument("--source-sha512", help="128-char lowercase hex SHA-512 of source tarball (Alpine)")
    p.add_argument("--check", action="store_true", help="Verify manifests without writing")
    p.add_argument("--release", action="store_true", help="With --check, treat placeholders as errors")
    p.add_argument("--channel", action="append", metavar="NAME", help="With --check, limit to channel (repeatable)")
    p.add_argument("--self-test", action="store_true", help="Run isolated self-test on a temp copy")
    args = p.parse_args(argv)
    repo_root = Path(__file__).resolve().parent.parent
    try:
        if not argv:
            run_self_test(repo_root)
            print("self-test: OK")
            return emit_check(repo_root, release=False, channels=set(CHANNELS))
        if args.release and not args.check:
            fail("--release can only be used with --check")
        if args.channel and not args.check:
            fail("--channel can only be used with --check")
        selected = validate_channels(args.channel)
        if args.self_test:
            run_self_test(repo_root)
            print("self-test: OK")
        if args.check:
            return emit_check(repo_root, release=args.release, channels=selected)
        if args.self_test and not any((args.version, args.sha256sums, args.source_sha256, args.source_sha512)):
            return 0
        if not (args.version and args.sha256sums and args.source_sha256):
            fail("update mode requires --version, --sha256sums, and --source-sha256")
        validate_version(args.version, "--version")
        sums = parse_sha256sums(args.sha256sums, args.version)
        for w in update_manifests(repo_root, args.version, sums, args.source_sha256, args.source_sha512):
            print(w, file=sys.stderr)
        print(f"updated manifests to {args.version}")
        return 0
    except PackagingError as exc:
        print(f"ERROR: {exc}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
