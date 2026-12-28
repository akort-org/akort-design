#!/bin/sh

die() {
  printf 'error: %s\n' "$*" >&2
  exit 1
}

warn() {
  printf 'warning: %s\n' "$*" >&2
}

usage() {
  cat <<'EOF'
Usage: install.sh [OPTIONS]

Install a prebuilt akort-design release binary with SHA-256 verification.

Options:
  -v, --version VERSION     Release version to install (e.g. 1.0.0 or v1.0.0; default: latest)
  -d, --install-dir DIR     Installation directory (default: $HOME/.local/bin)
  -t, --target TARGET       Override detected target triple
  -h, --help                Show this help message and exit

Environment variables:
  AKORT_DESIGN_VERSION      Release version (default: latest)
  AKORT_DESIGN_INSTALL_DIR  Installation directory (default: $HOME/.local/bin)
  AKORT_DESIGN_TARGET       Override target triple (e.g. x86_64-unknown-linux-musl)
  AKORT_DESIGN_BASE_URL     Override release repository base URL (default: https://github.com/akort-org/akort-design)
                            Must use https:// (http:// loopback addresses are permitted for local tests only)

Supported targets:
  x86_64-unknown-linux-gnu      (Linux x86_64, glibc >= 2.35)
  aarch64-unknown-linux-gnu     (Linux aarch64, glibc >= 2.35)
  x86_64-unknown-linux-musl     (Linux x86_64 static musl, CPU-only)
  x86_64-apple-darwin           (macOS x86_64)
  aarch64-apple-darwin          (macOS arm64)
EOF
}

cleanup() {
  if [ -n "${TMP_INSTALL_BIN:-}" ] && [ -e "$TMP_INSTALL_BIN" ]; then
    rm -f "$TMP_INSTALL_BIN"
  fi
  if [ -n "${TMP_WORK_DIR:-}" ] && [ -d "$TMP_WORK_DIR" ]; then
    rm -rf "$TMP_WORK_DIR"
  fi
}

is_loopback_http_url() {
  case "$1" in
    http://127.0.0.1|http://127.0.0.1:*|http://127.0.0.1/*) return 0 ;;
    http://localhost|http://localhost:*|http://localhost/*) return 0 ;;
    http://\[::1\]|http://\[::1\]:*|http://\[::1\]/*) return 0 ;;
    *) return 1 ;;
  esac
}

validate_url() {
  case "$1" in
    https://*) return 0 ;;
    *)
      if is_loopback_http_url "$1"; then
        return 0
      fi
      die "refusing insecure URL '$1': only https:// URLs are allowed (loopback http:// is permitted for local tests only)"
      ;;
  esac
}

validate_target() {
  case "$1" in
    x86_64-unknown-linux-gnu|\
    aarch64-unknown-linux-gnu|\
    x86_64-unknown-linux-musl|\
    x86_64-apple-darwin|\
    aarch64-apple-darwin)
      return 0
      ;;
    *)
      die "unsupported target '$1'; valid targets: x86_64-unknown-linux-gnu, aarch64-unknown-linux-gnu, x86_64-unknown-linux-musl, x86_64-apple-darwin, aarch64-apple-darwin"
      ;;
  esac
}

detect_glibc_version() {
  if command -v getconf >/dev/null 2>&1; then
    gc_out=$(getconf GNU_LIBC_VERSION 2>/dev/null || true)
    case "$gc_out" in
      glibc\ [0-9]*.[0-9]*)
        printf '%s\n' "${gc_out#glibc }"
        return 0
        ;;
    esac
  fi
  if command -v ldd >/dev/null 2>&1; then
    ldd_line=$(ldd --version 2>&1 | head -n 1 || true)
    case "$ldd_line" in
      *GLIBC*|*GNU\ libc*|*glibc*)
        ver=$(printf '%s\n' "$ldd_line" | awk '{print $NF}')
        case "$ver" in
          [0-9]*.[0-9]*)
            printf '%s\n' "$ver"
            return 0
            ;;
        esac
        ;;
    esac
  fi
  return 1
}

is_musl_linux() {
  if command -v ldd >/dev/null 2>&1; then
    ldd_out=$(ldd --version 2>&1 || true)
    case "$ldd_out" in
      *musl*) return 0 ;;
    esac
  fi
  if command -v getconf >/dev/null 2>&1 && getconf GNU_LIBC_VERSION >/dev/null 2>&1; then
    return 1
  fi
  for loader in /lib/ld-musl-*.so.1 /usr/lib/ld-musl-*.so.1; do
    if [ -e "$loader" ]; then
      return 0
    fi
  done
  return 1
}

check_glibc_min() {
  glibc_ver="$1"
  arch="$2"
  major="${glibc_ver%%.*}"
  rest="${glibc_ver#*.}"
  minor="${rest%%.*}"
  case "${major}${minor}" in
    ''|*[!0-9]*)
      die "could not parse detected glibc version '$glibc_ver'"
      ;;
  esac
  if [ "$major" -lt 2 ] || { [ "$major" -eq 2 ] && [ "$minor" -lt 35 ]; }; then
    if [ "$arch" = "x86_64" ]; then
      die "detected glibc $glibc_ver, but x86_64-unknown-linux-gnu requires glibc >= 2.35; refusing to switch targets silently. Re-run with AKORT_DESIGN_TARGET=x86_64-unknown-linux-musl to install the static CPU-only musl build."
    fi
    die "detected glibc $glibc_ver, but aarch64-unknown-linux-gnu requires glibc >= 2.35 and no musl build is published for aarch64."
  fi
}

detect_target() {
  os_raw=$(uname -s)
  arch_raw=$(uname -m)

  case "$os_raw" in
    Linux) os="linux" ;;
    Darwin) os="darwin" ;;
    *)
      die "unsupported operating system '$os_raw'; supported: Linux (x86_64, aarch64), macOS (arm64, x86_64)"
      ;;
  esac

  case "$arch_raw" in
    x86_64|amd64) arch="x86_64" ;;
    aarch64|arm64) arch="aarch64" ;;
    *)
      die "unsupported CPU architecture '$arch_raw' on $os_raw; supported: x86_64, aarch64/arm64"
      ;;
  esac

  if [ "$os" = "darwin" ]; then
    printf '%s\n' "${arch}-apple-darwin"
    return 0
  fi

  if is_musl_linux; then
    if [ "$arch" = "x86_64" ]; then
      printf '%s\n' "x86_64-unknown-linux-musl"
      return 0
    fi
    die "unsupported platform: Linux $arch with musl libc; prebuilt musl binaries are only published for x86_64-unknown-linux-musl"
  fi

  if glibc_ver=$(detect_glibc_version); then
    check_glibc_min "$glibc_ver" "$arch"
    printf '%s\n' "${arch}-unknown-linux-gnu"
    return 0
  fi

  die "unable to detect Linux C library (expected glibc or musl); set AKORT_DESIGN_TARGET explicitly"
}

detect_downloader() {
  if command -v curl >/dev/null 2>&1; then
    printf '%s\n' "curl"
    return 0
  fi
  if command -v wget >/dev/null 2>&1; then
    if wget --help 2>&1 | grep -q -- '--https-only'; then
      printf '%s\n' "wget-gnu"
    else
      printf '%s\n' "wget-busybox"
    fi
    return 0
  fi
  die "neither curl nor wget was found; install one to download akort-design"
}

validate_redirect_headers() {
  hdr_file="$1"
  loc_file="${TMP_WORK_DIR}/redirect.locations"
  awk 'tolower($0) ~ /^[[:space:]]*location:[[:space:]]*/ { sub(/^[[:space:]]*[Ll][Oo][Cc][Aa][Tt][Ii][Oo][Nn]:[[:space:]]*/, ""); sub(/\r$/, ""); print }' "$hdr_file" > "$loc_file"
  while IFS= read -r loc; do
    case "$loc" in
      ''|/*) ;;
      *) validate_url "$loc" ;;
    esac
  done < "$loc_file"
}

resolve_latest_tag() {
  downloader="$1"
  base_url="$2"
  latest_url="${base_url}/releases/latest"
  validate_url "$latest_url"

  case "$downloader" in
    curl)
      if is_loopback_http_url "$latest_url"; then
        final_url=$(curl -fsSL --proto '=http,https' -o /dev/null -w '%{url_effective}' "$latest_url") || die "failed to resolve latest release from $latest_url"
      else
        final_url=$(curl -fsSL --proto '=https' --tlsv1.2 -o /dev/null -w '%{url_effective}' "$latest_url") || die "failed to resolve latest release from $latest_url"
      fi
      validate_url "$final_url"
      ;;
    wget-gnu|wget-busybox)
      hdr_file="${TMP_WORK_DIR}/latest.headers"
      wget_rc=0
      if [ "$downloader" = "wget-gnu" ] && ! is_loopback_http_url "$latest_url"; then
        wget -S --spider --https-only "$latest_url" >"$hdr_file" 2>&1 || wget_rc=$?
      else
        wget -S --spider "$latest_url" >"$hdr_file" 2>&1 || wget_rc=$?
      fi
      validate_redirect_headers "$hdr_file"
      if [ "$wget_rc" -ne 0 ]; then
        die "failed to resolve latest release from $latest_url"
      fi
      final_url=$(awk 'tolower($0) ~ /^[[:space:]]*location:[[:space:]]*/ { sub(/^[[:space:]]*[Ll][Oo][Cc][Aa][Tt][Ii][Oo][Nn]:[[:space:]]*/, ""); sub(/\r$/, ""); last = $0 } END { print last }' "$hdr_file")
      if [ -z "$final_url" ]; then
        die "could not find redirect Location header from $latest_url"
      fi
      case "$final_url" in
        /*) final_url="${base_url}${final_url}" ;;
      esac
      validate_url "$final_url"
      ;;
  esac

  clean_url="${final_url%%[\?#]*}"
  case "$clean_url" in
    */releases/tag/*)
      tag="${clean_url##*/releases/tag/}"
      ;;
    *)
      die "unexpected latest release redirect target '$final_url'"
      ;;
  esac
  tag="${tag%/}"
  if [ -z "$tag" ]; then
    die "resolved empty release tag from '$final_url'"
  fi
  printf '%s\n' "$tag"
}

download_file() {
  downloader="$1"
  url="$2"
  dest="$3"
  validate_url "$url"

  case "$downloader" in
    curl)
      if is_loopback_http_url "$url"; then
        eff_url=$(curl -fsSL --proto '=http,https' -o "$dest" -w '%{url_effective}' "$url") || die "failed to download $url"
      else
        eff_url=$(curl -fsSL --proto '=https' --tlsv1.2 -o "$dest" -w '%{url_effective}' "$url") || die "failed to download $url"
      fi
      validate_url "$eff_url"
      ;;
    wget-gnu)
      if is_loopback_http_url "$url"; then
        hdr_file="${TMP_WORK_DIR}/download.headers"
        wget_rc=0
        wget -q -S -O "$dest" "$url" 2>"$hdr_file" || wget_rc=$?
        validate_redirect_headers "$hdr_file"
        if [ "$wget_rc" -ne 0 ]; then
          die "failed to download $url"
        fi
      else
        wget -q --https-only -O "$dest" "$url" || die "failed to download $url"
      fi
      ;;
    wget-busybox)
      hdr_file="${TMP_WORK_DIR}/download.headers"
      wget_rc=0
      wget -q -S -O "$dest" "$url" 2>"$hdr_file" || wget_rc=$?
      validate_redirect_headers "$hdr_file"
      if [ "$wget_rc" -ne 0 ]; then
        die "failed to download $url"
      fi
      ;;
  esac
}

compute_sha256() {
  file_path="$1"
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$file_path" | awk '{print tolower($1)}'
    return 0
  fi
  if command -v shasum >/dev/null 2>&1; then
    shasum -a 256 "$file_path" | awk '{print tolower($1)}'
    return 0
  fi
  die "neither sha256sum nor shasum was found; cannot verify download integrity"
}

verify_sha256() {
  archive_path="$1"
  archive_name="$2"
  sums_file="$3"

  expected_sum=$(awk -v target="$archive_name" '
    NF >= 2 {
      file = $2
      sub(/^\*/, "", file)
      if (file == target) {
        print tolower($1)
        found = 1
        exit 0
      }
    }
    END {
      if (!found) {
        exit 1
      }
    }
  ' "$sums_file" 2>/dev/null || true)

  if [ -z "$expected_sum" ]; then
    die "checksum entry for '$archive_name' is missing from SHA256SUMS.txt"
  fi
  case "$expected_sum" in
    *[!0-9a-f]*)
      die "invalid SHA-256 entry '$expected_sum' for '$archive_name' in SHA256SUMS.txt"
      ;;
  esac
  if [ "${#expected_sum}" -ne 64 ]; then
    die "invalid SHA-256 length for '$archive_name' in SHA256SUMS.txt"
  fi

  actual_sum=$(compute_sha256 "$archive_path")
  if [ "$actual_sum" != "$expected_sum" ]; then
    die "SHA-256 mismatch for '$archive_name': expected $expected_sum, got $actual_sum"
  fi
}

main() {
  set -eu

  version="${AKORT_DESIGN_VERSION:-latest}"
  install_dir="${AKORT_DESIGN_INSTALL_DIR:-${HOME:-}/.local/bin}"
  target="${AKORT_DESIGN_TARGET:-}"
  base_url="${AKORT_DESIGN_BASE_URL:-https://github.com/akort-org/akort-design}"

  while [ "$#" -gt 0 ]; do
    case "$1" in
      -v|--version)
        [ "$#" -ge 2 ] || die "option '$1' requires an argument"
        version="$2"
        shift 2
        ;;
      --version=*)
        version="${1#*=}"
        shift
        ;;
      -d|--install-dir)
        [ "$#" -ge 2 ] || die "option '$1' requires an argument"
        install_dir="$2"
        shift 2
        ;;
      --install-dir=*)
        install_dir="${1#*=}"
        shift
        ;;
      -t|--target)
        [ "$#" -ge 2 ] || die "option '$1' requires an argument"
        target="$2"
        shift 2
        ;;
      --target=*)
        target="${1#*=}"
        shift
        ;;
      -h|--help)
        usage
        exit 0
        ;;
      *)
        die "unknown option '$1' (run with --help for usage)"
        ;;
    esac
  done

  if [ -z "$install_dir" ] || [ "$install_dir" = "/.local/bin" ]; then
    die "install directory could not be determined; pass --install-dir or set HOME"
  fi
  while [ "$install_dir" != "/" ]; do
    case "$install_dir" in
      */) install_dir="${install_dir%/}" ;;
      *) break ;;
    esac
  done

  base_url="${base_url%/}"
  validate_url "$base_url"

  if [ -n "$target" ]; then
    validate_target "$target"
  else
    target=$(detect_target)
  fi

  downloader=$(detect_downloader)
  if ! command -v sha256sum >/dev/null 2>&1 && ! command -v shasum >/dev/null 2>&1; then
    die "neither sha256sum nor shasum was found; cannot verify download integrity"
  fi
  if ! command -v tar >/dev/null 2>&1; then
    die "tar was not found; cannot extract release archive"
  fi

  TMP_WORK_DIR=""
  TMP_INSTALL_BIN=""
  trap cleanup EXIT HUP INT TERM
  TMP_WORK_DIR=$(mktemp -d) || die "failed to create temporary directory"

  if [ "$version" = "latest" ]; then
    tag=$(resolve_latest_tag "$downloader" "$base_url")
  else
    case "$version" in
      v*) tag="$version" ;;
      *) tag="v${version}" ;;
    esac
  fi

  ver_num="${tag#v}"
  case "$ver_num" in
    ''|*/*|*\ *|*..*|*[![:alnum:].+-]*)
      die "invalid release version '$tag'"
      ;;
  esac

  top_dir="akort-design-v${ver_num}-${target}"
  archive_name="${top_dir}.tar.gz"
  sums_url="${base_url}/releases/download/${tag}/SHA256SUMS.txt"
  archive_url="${base_url}/releases/download/${tag}/${archive_name}"
  sums_path="${TMP_WORK_DIR}/SHA256SUMS.txt"
  archive_path="${TMP_WORK_DIR}/${archive_name}"

  printf 'Downloading akort-design %s for %s...\n' "$tag" "$target"
  download_file "$downloader" "$sums_url" "$sums_path"
  download_file "$downloader" "$archive_url" "$archive_path"

  verify_sha256 "$archive_path" "$archive_name" "$sums_path"

  extract_dir="${TMP_WORK_DIR}/extract"
  mkdir -p "$extract_dir"
  tar -xzf "$archive_path" -C "$extract_dir"

  src_bin="${extract_dir}/${top_dir}/akort-design"
  if [ ! -f "$src_bin" ]; then
    die "expected binary '${top_dir}/akort-design' missing from archive '${archive_name}'"
  fi

  mkdir -p "$install_dir"
  # Stage inside the target directory so the final mv is an atomic same-filesystem rename.
  TMP_INSTALL_BIN=$(mktemp "${install_dir}/.akort-design.tmp.XXXXXX") || die "failed to create staging file in $install_dir"
  cp "$src_bin" "$TMP_INSTALL_BIN"
  chmod 0755 "$TMP_INSTALL_BIN"
  mv -f "$TMP_INSTALL_BIN" "${install_dir}/akort-design"
  TMP_INSTALL_BIN=""

  printf 'Installed akort-design %s (%s) to %s/akort-design\n' "$tag" "$target" "$install_dir"

  if [ "$target" = "x86_64-unknown-linux-musl" ]; then
    printf 'Note: x86_64-unknown-linux-musl is a static CPU-only build (--no-default-features; GPU/Vulkan rendering is disabled).\n'
  fi

  case ":${PATH:-}:" in
    *":${install_dir}:"*) ;;
    *)
      warn "'${install_dir}' is not on your PATH. Add it with: export PATH=\"${install_dir}:\$PATH\""
      ;;
  esac
}

main "$@"
