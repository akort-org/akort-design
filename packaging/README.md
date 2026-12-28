# Packaging & Release Maintenance

Maintainer runbook for `akort-design` packaging manifests, release automation, and downstream distribution submissions.

- **Contract:** MSRV `1.100.1`, crate license `MIT`, binary distro SPDX `MIT AND OFL-1.1 AND ISC` (bundles Inter/JetBrains Mono OFL-1.1 fonts and Lucide ISC icons), optional runtime Vulkan loader (`libvulkan1` / `vulkan-loader` / `vulkan-icd-loader`).
- **Provenance notice:** The packaging manifests under `packaging/` were machine-written (AI-generated). Before submitting any file upstream, audit, test, replace placeholder maintainer identities, and follow the target project's contribution and AI-usage rules listed below (notably, **Gentoo forbids AI-generated contributions**, so `packaging/gentoo/` must not be submitted as-is).

## 1. Channels & Status

Toolchain and build status measured `2026-12-28` (MSRV `1.100.1`):

| File(s) | Channel | Who builds | Status & blocker (`2026-12-28`) |
|---|---|---|---|
| `Cargo.toml` (`[package]`, `[package.metadata.binstall]`) | crates.io & `cargo-binstall` | `release.yml` (`publish-crates`) or manual `cargo publish` | Not published yet. First publish requires API token; Trusted Publishing (OIDC) only works after crate exists. |
| `.github/workflows/release.yml`, `Cargo.toml` (`deb`, `generate-rpm`) | GitHub Releases (5 `.tar.gz`, 2 `.deb`, 2 `.rpm`, `SHA256SUMS.txt`) | GitHub Actions (`ubuntu-22.04`, `ubuntu-22.04-arm`, `macos-15`, `macos-15-intel`) | Not published yet. Public tag `v1.0.0` (`835fe6b2`) predates this packaging; requires a new version tag (or moving `v1.0.0`). |
| `packaging/install.sh` | Shell (`curl`) installer | Consumes GitHub Releases (`SHA256SUMS.txt` verified) | Ready; blocked on first GitHub Release. |
| `packaging/homebrew/akort-design.rb` | Homebrew (`akort-org/homebrew-tap`) | Automated by `release.yml` (`publish-homebrew`) | Blocked: `akort-org/homebrew-tap` repo does not exist publicly yet; 64-zero placeholder checksums; Homebrew install not built/tested. |
| `packaging/aur/akort-design-bin/{PKGBUILD,.SRCINFO}` | AUR (`akort-design-bin`) | Automated by `release.yml` (`publish-aur`) | Not published yet; 64-zero placeholder checksums; `-bin` and `aarch64` not built. |
| `packaging/aur/akort-design/{PKGBUILD,.SRCINFO}` | AUR (`akort-design`, source) | Maintainer manual push (`makepkg`) | Arch `rust 1.101.0` OK; `x86_64` source package built with tests. `aarch64` not built; not pushed to AUR. |
| `packaging/rpm/akort-design.spec` | Fedora Copr / RPM source | Copr / `rpmbuild` (offline vendor tarball) | Fedora 45 `rust 1.100.1` OK; `x86_64` built with tests. `aarch64` not built; not uploaded to Copr. |
| `flake.nix`, `packaging/nix/package.nix` | Nix flake & Nixpkgs (`pkgs/by-name`) | Nix / Hydra | `nixos-unstable` `rustc 1.100.1` OK; `x86_64-linux` built with tests. Nixpkgs dropped `x86_64-darwin`, so `flake.nix` pins `nixpkgs-26.05-darwin` + `oxalica/rust-overlay` (EOL end of 2026). `aarch64` not built; no Nixpkgs PR yet. |
| `packaging/alpine/APKBUILD` | Alpine Linux `aports` (`testing/`) | Alpine builders (`abuild`) | Alpine edge `rust 1.101.0` OK; `x86_64` built with tests. `aarch64` not built; no MR yet. |
| `packaging/void/template` | Void Linux `void-packages` | Void `xbps-src` | **BLOCKED:** Void ships `rust 1.99.0` (< MSRV `1.100.1`). Not built. |
| `packaging/gentoo/akort-design-1.0.0.ebuild`, `packaging/gentoo/metadata.xml` | Gentoo GURU | Portage / user build | **BLOCKED:** Gentoo has no `rust >= 1.100.1` in tree, and Gentoo forbids AI-generated contributions (must be rewritten by a human). Not built. |

## 2. Release Order & Workflow Facts

### Critical Constraints

- **Existing `v1.0.0` tag:** Public tag `v1.0.0` points to commit `835fe6b2`, which does **not** contain `.github/workflows/release.yml` or `packaging/`. The release workflow cannot run from it; the owner must cut a new version tag (e.g. `v1.0.1`) or explicitly decide to move `v1.0.0`.
- **crates.io immutability:** Published crate versions are permanent (they can only be yanked, never overwritten or deleted).
- **Tag push vs. `dry_run`:** Pushing any `v*` tag triggers `.github/workflows/release.yml` **for real** (`dry_run=false`). `dry_run` (`default: true`) is only available via `workflow_dispatch`, for the selected branch (no tag) or an existing `vX.Y.Z` tag. If a release run fails part-way, use "Re-run failed jobs": it continues from an existing GitHub Release only if the tag and every asset are identical, and fails otherwise.
- **Secrets & repository variables** checked by `.github/workflows/release.yml` (any unconfigured publish channel is skipped with a notice):
  - `CARGO_REGISTRY_TOKEN` (secret): crates.io API token fallback.
  - `CRATES_IO_TRUSTED_PUBLISHING=true` (repository variable): switches crates.io publish to OIDC via `rust-lang/crates-io-auth-action` (takes precedence over `CARGO_REGISTRY_TOKEN`). Trusted Publishing can only be configured **after** the crate already exists on crates.io ([crates.io Trusted Publishing docs](https://crates.io/docs/trusted-publishing)).
  - `HOMEBREW_TAP_TOKEN` (secret): write token for `akort-org/homebrew-tap`.
  - `AUR_SSH_PRIVATE_KEY` (secret): SSH private key for `ssh://aur@aur.archlinux.org` (automates `akort-design-bin` only).

### Step-by-Step Release Order

1. **Bump version** in `Cargo.toml` (refresh `Cargo.lock` with `cargo update --workspace`), commit, and push to `main`.
2. **Dry run before tagging:** with the release commit on `main`, run the workflow without a tag. It builds all 5 targets, the `.deb` and `.rpm` packages and `SHA256SUMS.txt` as workflow artifacts; it creates no release and publishes nothing:
   ```bash
   gh workflow run release.yml --ref main -f dry_run=true
   ```
3. **Tag & release:** Create and push tag `vX.Y.Z` matching `Cargo.toml` (or run `gh workflow run release.yml -f tag=vX.Y.Z -f dry_run=false` if the tag already exists without a GitHub Release).
4. **Sync checksums in `main`:** Download `SHA256SUMS.txt` from the GitHub Release and the source archive `https://github.com/akort-org/akort-design/archive/refs/tags/vX.Y.Z.tar.gz`, compute both hashes, and run `scripts/update-packaging.py`:
   ```bash
   curl -fsSL "https://github.com/akort-org/akort-design/releases/download/vX.Y.Z/SHA256SUMS.txt" -o /tmp/SHA256SUMS.txt
   curl -fsSL "https://github.com/akort-org/akort-design/archive/refs/tags/vX.Y.Z.tar.gz" -o /tmp/vX.Y.Z.tar.gz
   SRC_SHA256=$(sha256sum /tmp/vX.Y.Z.tar.gz | awk '{print $1}')
   SRC_SHA512=$(sha512sum /tmp/vX.Y.Z.tar.gz | awk '{print $1}')

   python3 -B scripts/update-packaging.py \
     --version X.Y.Z \
     --sha256sums /tmp/SHA256SUMS.txt \
     --source-sha256 "$SRC_SHA256" \
     --source-sha512 "$SRC_SHA512"
   ```
   Omitting `--source-sha512` writes a 128-zero placeholder into `packaging/alpine/APKBUILD` with a warning.
5. **Manual manifest updates** not filled by `update-packaging.py`:
   - **Nix (`packaging/nix/package.nix`):** On a version change, `update-packaging.py` resets `src.hash` and `cargoHash` to the fake hash `sha256-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=`. Compute `src.hash` and `cargoHash` manually:
     ```bash
     nix hash convert --hash-algo sha256 --to sri \
       "$(nix-prefetch-url --unpack https://github.com/akort-org/akort-design/archive/refs/tags/vX.Y.Z.tar.gz)"
     ```
     Paste the resulting SRI hash into `src.hash`, run a Nix build against `packaging/nix/package.nix`, and copy the expected SRI hash reported in the `cargoHash` mismatch error.
   - **Gentoo `Manifest`:** `update-packaging.py` renames `packaging/gentoo/akort-design-X.Y.Z.ebuild` and refreshes `CRATES` from `Cargo.lock`, but does not generate a Portage `Manifest`. Generate `Manifest` inside the Gentoo overlay (`pkgdev manifest` or `ebuild akort-design-X.Y.Z.ebuild manifest`) when maintaining a human-authored ebuild.
   - **RPM `%changelog`:** Append a release entry in `packaging/rpm/akort-design.spec` if needed.
6. **Verify manifests:**
   ```bash
   python3 -B scripts/update-packaging.py --self-test
   python3 -B scripts/update-packaging.py --check --release
   # Or restrict to specific channels (homebrew, aur, aur-bin, nix, gentoo, rpm, alpine, void):
   python3 -B scripts/update-packaging.py --check --release --channel homebrew --channel aur-bin
   ```
7. **Commit** the updated `packaging/` files to `main` and push any manual downstream channels.

## 3. Channel-by-Channel Instructions & Policies

### crates.io (and `cargo-binstall`)

- **First publish:** Perform once with a temporary crates.io API token (either locally via `cargo publish --locked` or via the `CARGO_REGISTRY_TOKEN` GitHub secret), because Trusted Publishing cannot bootstrap a new crate ([crates.io Trusted Publishing docs](https://crates.io/docs/trusted-publishing)).
- **Subsequent publishes:** In crates.io crate settings, configure Trusted Publishing for `akort-org/akort-design` workflow `release.yml`, revoke the API token, remove `CARGO_REGISTRY_TOKEN`, and set repository variable `CRATES_IO_TRUSTED_PUBLISHING=true`.
- **`cargo-binstall`:** Uses `[package.metadata.binstall]` in `Cargo.toml` automatically once published on crates.io and GitHub Releases.

### Homebrew (`akort-org/homebrew-tap`)

- **Setup:** `https://github.com/akort-org/homebrew-tap` does **not** exist publicly yet. Create the repository with a `Formula/` directory and store a write-scoped PAT in the `HOMEBREW_TAP_TOKEN` secret on `akort-org/akort-design`.
- **Publishing:** Automated by `release.yml` (`publish-homebrew`), which runs `update-packaging.py`, validates with `--check --release --channel homebrew`, copies `packaging/homebrew/akort-design.rb` to `Formula/akort-design.rb`, and pushes.
- **Local verification:**
  ```bash
  # Homebrew refuses formulae given by path, so use a throwaway local tap.
  brew tap-new --no-git akort-org/local
  cp packaging/homebrew/akort-design.rb "$(brew --repository akort-org/local)/Formula/"
  brew audit --strict --online akort-org/local/akort-design
  brew install akort-org/local/akort-design
  brew test akort-org/local/akort-design
  brew untap --force akort-org/local
  ```

### Arch Linux AUR (`akort-design-bin` and `akort-design`)

- **Setup:** Create an AUR account, generate a dedicated key (`ssh-keygen -t ed25519 -f ~/.ssh/aur`), upload the public key under AUR Account Settings, and test `ssh -T aur@aur.archlinux.org`. Put the private key in GitHub secret `AUR_SSH_PRIVATE_KEY`. Push the first `akort-design-bin` by hand with a real `# Maintainer:` line: the workflow keeps that line on every update and stops if there is none.
- **Automation boundary:** `release.yml` automates **`akort-design-bin` only** (pushes `PKGBUILD` and `.SRCINFO` to `ssh://aur@aur.archlinux.org/akort-design-bin.git` branch `master`, with the `aur.archlinux.org` Ed25519 host key pinned). The source package **`akort-design` is manual**.
- **Manual submission / update (for `akort-design`, or initial bootstrap):** Replace the placeholder `# Maintainer:` line, test locally, regenerate `.SRCINFO`, and push to `master`:
  ```bash
  git clone ssh://aur@aur.archlinux.org/akort-design.git /tmp/aur-akort-design
  cp packaging/aur/akort-design/PKGBUILD /tmp/aur-akort-design/PKGBUILD
  cd /tmp/aur-akort-design
  # Edit # Maintainer: with real submitter identity
  makepkg -s --check
  makepkg --printsrcinfo > .SRCINFO
  git add PKGBUILD .SRCINFO
  git commit -m "akort-design X.Y.Z-1"
  git push origin HEAD:master
  ```
- **Policy:** Follow [ArchWiki AUR submission guidelines](https://wiki.archlinux.org/title/AUR_submission_guidelines) (accurate `.SRCINFO`, `-bin` suffix for prebuilts, active maintenance). The AUR submission guidelines do not publish a separate AI-specific clause, but maintainers are strictly accountable for every line submitted and unvetted submissions risk deletion.

### Fedora Copr (RPM Source)

- **Vendor tarball:** `packaging/rpm/akort-design.spec` expects `Source0` (`akort-design-X.Y.Z.tar.gz`) and offline crates in `Source1` (`akort-design-X.Y.Z-vendor.tar.xz`). Generate `Source1` from the tagged checkout:
  ```bash
  cargo vendor vendor && tar -cJf akort-design-X.Y.Z-vendor.tar.xz vendor
  ```
- **Build & submit:** Replace the placeholder `%changelog` packager identity in `packaging/rpm/akort-design.spec`, place `Source0` and `Source1` in `~/rpmbuild/SOURCES/`, build the SRPM, and submit to Copr (Fedora `>= 45` for `rust >= 1.100.1`):
  ```bash
  rpmbuild -bs packaging/rpm/akort-design.spec
  copr-cli build <owner>/<project> ~/rpmbuild/SRPMS/akort-design-X.Y.Z-1.*.src.rpm
  ```
- **Policy:** Fedora's [AI-Assisted Contributions Policy](https://docs.fedoraproject.org/en-US/council/policies/ai-assisted-contributions-policy/) allows AI assistance with full human accountability, testing, and license compliance, and requires disclosure (e.g. an `Assisted-by:` commit trailer) when a significant portion comes from an AI tool.

### Nixpkgs PR (`pkgs/by-name`)

- **Path & hashes:** Place `packaging/nix/package.nix` at `pkgs/by-name/ak/akort-design/package.nix` in a fork of `NixOS/nixpkgs` (see [pkgs/by-name/README.md](https://github.com/NixOS/nixpkgs/blob/master/pkgs/by-name/README.md)), add a real entry to `meta.maintainers`, and ensure `src.hash` and `cargoHash` match the tagged release.
- **Test locally:**
  ```bash
  nix-build -A akort-design
  ./result/bin/akort-design --version
  ```
- **Note on `x86_64-darwin`:** Nixpkgs dropped `x86_64-darwin`; `flake.nix` keeps `x86_64-darwin` working via `nixpkgs-26.05-darwin` + `oxalica/rust-overlay`, which reaches end of life at the end of 2026.
- **Policy:** Nixpkgs' [Automation/AI Policy (`CONTRIBUTING.md`)](https://github.com/NixOS/nixpkgs/blob/master/CONTRIBUTING.md#automationai-policy) requires a responsible human in the loop who thoroughly reviews and understands the submission, plus transparent disclosure (such as an `Assisted-by:` commit trailer) for non-trivial AI assistance.

### Alpine Linux `aports` MR (`testing/`)

- **Steps:** Fork `https://gitlab.alpinelinux.org/alpine/aports`, copy `packaging/alpine/APKBUILD` to `testing/akort-design/APKBUILD`, replace the placeholder `# Maintainer:` header with a real person, refresh checksums, build/test, lint, and open an MR against `master`:
  ```bash
  cd testing/akort-design
  abuild checksum
  abuild -r
  apkbuild-lint APKBUILD
  git add APKBUILD
  git commit -m "testing/akort-design: new aport"
  ```
- **Policy:** Alpine's [aports CONTRIBUTING.md](https://gitlab.alpinelinux.org/alpine/aports/-/blob/master/CONTRIBUTING.md) and [AI-policy.md](https://gitlab.alpinelinux.org/alpine/aports/-/blob/master/AI-policy.md) permit AI assistance provided a human fully understands, tests, and owns the submission. Commit authors and email trailers must be real persons, and **crediting AI tools in commit messages (`Co-authored-by:`, `Assisted-by:`) is forbidden** (optional context belongs in the MR description if helpful).

### Void Linux `void-packages` PR

- **Blocker:** Currently blocked because Void ships `rust 1.99.0` (< MSRV `1.100.1`) as of `2026-12-28`.
- **Steps once unblocked:** Fork `https://github.com/void-linux/void-packages`, place the template at `srcpkgs/akort-design/template`, replace the placeholder `maintainer=` field with a real submitter, verify, and open a PR:
  ```bash
  ./xbps-src pkg akort-design
  ./xbps-src check akort-design
  xlint srcpkgs/akort-design/template
  ```
- **Policy:** Void's [void-packages CONTRIBUTING.md](https://github.com/void-linux/void-packages/blob/master/CONTRIBUTING.md) ("AI Usage") states that contributions are expected to be made by humans, all submitted content must originate from and be understood by the contributor (AI is limited to research/learning), **all AI usage must be disclosed**, and AI review tools must not be brought into PRs. Re-author and verify `template` directly as a human before submitting, and disclose any AI involvement per policy.

### Gentoo GURU

- **Blockers:**
  1. **Toolchain:** Gentoo has no `dev-lang/rust >= 1.100.1` in tree as of `2026-12-28`.
  2. **AI contribution ban:** The Gentoo Council's [AI Policy](https://wiki.gentoo.org/wiki/Project:Council/AI_policy) expressly **forbids contributing any content created with the assistance of NLP/generative AI tools** to Gentoo, including [Gentoo GURU](https://wiki.gentoo.org/wiki/Project:GURU) ebuilds and `metadata.xml`.
- **Action:** **Do not submit** `packaging/gentoo/akort-design-1.0.0.ebuild` or `packaging/gentoo/metadata.xml` to GURU, because they were machine-written. Once Gentoo has `dev-lang/rust >= 1.100.1`, a human contributor must author the ebuild and `metadata.xml` independently without AI assistance (using standard Gentoo tools such as `cargo-ebuild`, `pkgdev manifest`, and `pkgcheck scan`) and submit via the GURU workflow.
