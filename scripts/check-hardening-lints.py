#!/usr/bin/env python3
import pathlib
import re
import sys
from dataclasses import dataclass

MAX_LINES = 1000

FORBIDDEN_SERDE_JSON_ITEMS = (
    "Value",
    "Map",
    "Number",
    "json",
    "to_value",
    "from_value",
    "value",
    "map",
)

DENIED_LINTS = (
    "unsafe_code",
    "unwrap_used",
    "expect_used",
    "panic",
    "todo",
    "unimplemented",
    "dbg_macro",
    "exit",
    "mem_forget",
    "print_stdout",
    "print_stderr",
    "disallowed_types",
    "disallowed_methods",
    "disallowed_macros",
)

SERDE_DIRECT_RE = re.compile(
    r"\bserde_json\s*::\s*(?:"
    + "|".join(FORBIDDEN_SERDE_JSON_ITEMS)
    + r")\b"
)
JSON_MACRO_RE = re.compile(r"(?<![A-Za-z0-9_])json!\s*[\(\[\{]")
SERDE_USE_RE = re.compile(r"\buse\s+(?:::\s*)?serde_json\b[^;]*;", re.DOTALL)
SERDE_ALIAS_RE = re.compile(
    r"\buse\s+(?:::\s*)?serde_json\s+as\s+([A-Za-z_][A-Za-z0-9_]*)\s*;"
)
SERDE_FORBIDDEN_TOKEN_RE = re.compile(
    r"\b(?:" + "|".join(FORBIDDEN_SERDE_JSON_ITEMS) + r")\b"
)

UNSAFE_RE = re.compile(r"\bunsafe\s*(?:\{|fn\b|impl\b|trait\b|extern\b)")

DENIED_LINT_RE = re.compile(
    r"(?:clippy\s*::\s*)?\b(?:" + "|".join(DENIED_LINTS) + r")\b"
)
ALLOW_OR_EXPECT_RE = re.compile(r"\b(?:allow|expect)\s*\(")

SHELL_COMMAND_RE = re.compile(
    r"""\bCommand\s*::\s*new\s*\(\s*(?:[^();]{0,40})?["'](?:/(?:usr/)?bin/)?(?:sh|bash|zsh|cmd(?:\.exe)?|powershell(?:\.exe)?|pwsh(?:\.exe)?)["']""",
    re.IGNORECASE,
)

LOCAL_PATH_RE = re.compile(
    r"(?:/tmp/|/home/|/Users/|C:\\{1,2}Users\\{1,2})"
)

SECRET_PATTERNS = (
    (
        "secret-api-key",
        re.compile(r"(?<![A-Za-z0-9_-])sk-(?:proj-|live-|test-)?[A-Za-z0-9_-]{20,}\b"),
    ),
    (
        "secret-github-token",
        re.compile(r"(?<![A-Za-z0-9_])gh[pousr]_[A-Za-z0-9]{20,}\b"),
    ),
    (
        "secret-aws-key",
        re.compile(r"(?<![A-Za-z0-9])AKIA[0-9A-Z]{16}(?![A-Za-z0-9])"),
    ),
    (
        "secret-private-key",
        re.compile(r"BEGIN (?:RSA |EC |DSA |OPENSSH |PGP )?PRIVATE KEY"),
    ),
    (
        "secret-bearer-token",
        re.compile(r"Bearer [A-Za-z0-9._-]{20,}"),
    ),
)


@dataclass(frozen=True)
class StringLit:
    start: int
    end: int
    line: int
    content: str


@dataclass(frozen=True)
class ScannedRust:
    raw: str
    code_only: str
    no_comments: str
    strings: tuple[StringLit, ...]


def is_ident_char(ch: str) -> bool:
    return ch.isalnum() or ch == "_"


def line_number_at(text: str, pos: int) -> int:
    return text.count("\n", 0, pos) + 1


def count_logical_lines(text: str) -> int:
    if not text:
        return 0
    return text.count("\n") + (0 if text.endswith("\n") else 1)


def scan_rust(src: str) -> ScannedRust:
    n = len(src)
    code_chars = list(src)
    no_comment_chars = list(src)
    strings: list[StringLit] = []
    i = 0

    def blank(buf: list[str], start: int, end: int) -> None:
        for idx in range(start, end):
            if buf[idx] != "\n":
                buf[idx] = " "

    while i < n:
        ch = src[i]

        if ch == "/" and i + 1 < n and src[i + 1] == "/":
            start = i
            i += 2
            while i < n and src[i] != "\n":
                i += 1
            blank(code_chars, start, i)
            blank(no_comment_chars, start, i)
            continue

        if ch == "/" and i + 1 < n and src[i + 1] == "*":
            start = i
            i += 2
            depth = 1
            while i < n and depth > 0:
                if src[i] == "/" and i + 1 < n and src[i + 1] == "*":
                    depth += 1
                    i += 2
                elif src[i] == "*" and i + 1 < n and src[i + 1] == "/":
                    depth -= 1
                    i += 2
                else:
                    i += 1
            blank(code_chars, start, i)
            blank(no_comment_chars, start, i)
            continue

        prev_ident = i > 0 and is_ident_char(src[i - 1])

        raw_prefix = 0
        if not prev_ident:
            if ch == "r":
                raw_prefix = 1
            elif ch in ("b", "c") and i + 1 < n and src[i + 1] == "r":
                raw_prefix = 2
        if raw_prefix > 0:
            j = i + raw_prefix
            while j < n and src[j] == "#":
                j += 1
            if j < n and src[j] == '"':
                hashes = j - (i + raw_prefix)
                content_start = j + 1
                j = content_start
                closing = '"' + ("#" * hashes)
                end_pos = src.find(closing, j)
                if end_pos == -1:
                    end_pos = n
                    tok_end = n
                else:
                    tok_end = end_pos + len(closing)
                strings.append(
                    StringLit(
                        start=i,
                        end=tok_end,
                        line=line_number_at(src, i),
                        content=src[content_start:end_pos],
                    )
                )
                blank(code_chars, i, tok_end)
                i = tok_end
                continue

        str_prefix = 0
        if ch == '"':
            str_prefix = 0
        elif not prev_ident and ch in ("b", "c") and i + 1 < n and src[i + 1] == '"':
            str_prefix = 1
        else:
            str_prefix = -1

        if str_prefix >= 0:
            start = i
            j = i + str_prefix + 1
            content_start = j
            while j < n:
                if src[j] == "\\" and j + 1 < n:
                    j += 2
                    continue
                if src[j] == '"':
                    break
                j += 1
            content_end = j
            tok_end = j + 1 if j < n else n
            strings.append(
                StringLit(
                    start=start,
                    end=tok_end,
                    line=line_number_at(src, start),
                    content=src[content_start:content_end],
                )
            )
            blank(code_chars, start, tok_end)
            i = tok_end
            continue

        char_start = -1
        if ch == "'":
            char_start = i
        elif not prev_ident and ch == "b" and i + 1 < n and src[i + 1] == "'":
            char_start = i + 1

        if char_start >= 0:
            q = char_start + 1
            end_q = -1
            if q < n and src[q] == "\\":
                k = q + 1
                if k < n:
                    if src[k] == "u" and k + 1 < n and src[k + 1] == "{":
                        close = src.find("}", k + 2)
                        if close != -1 and close + 1 < n and src[close + 1] == "'":
                            end_q = close + 2
                    elif src[k] == "x" and k + 3 < n and src[k + 3] == "'":
                        end_q = k + 4
                    elif k + 1 < n and src[k + 1] == "'":
                        end_q = k + 2
            elif q + 1 < n and src[q] not in ("'", "\\", "\n", "\r") and src[q + 1] == "'":
                end_q = q + 2
            if end_q != -1:
                blank(code_chars, i, end_q)
                i = end_q
                continue

        i += 1

    return ScannedRust(
        raw=src,
        code_only="".join(code_chars),
        no_comments="".join(no_comment_chars),
        strings=tuple(strings),
    )


def find_matching_delim(text: str, open_idx: int, open_ch: str, close_ch: str) -> int:
    depth = 0
    n = len(text)
    i = open_idx
    while i < n:
        c = text[i]
        if c == open_ch:
            depth += 1
        elif c == close_ch:
            depth -= 1
            if depth == 0:
                return i
        i += 1
    return n - 1


def is_cfg_test_attr(attr_body: str) -> bool:
    compact = re.sub(r"\s+", "", attr_body)
    if compact == "cfg(test)":
        return True
    if compact.startswith("cfg(all(") and compact.endswith("))"):
        inner = compact[len("cfg(all(") : -2]
        if "not(test)" in inner:
            return False
        parts = [p for p in inner.split(",") if p]
        return "test" in parts
    return False


def find_cfg_test_spans(code_only: str) -> list[tuple[int, int]]:
    spans: list[tuple[int, int]] = []
    n = len(code_only)
    i = 0
    while i < n - 1:
        if code_only[i] == "#" and code_only[i + 1] == "[":
            close_bracket = find_matching_delim(code_only, i + 1, "[", "]")
            body = code_only[i + 2 : close_bracket]
            if is_cfg_test_attr(body):
                j = close_bracket + 1
                while j < n:
                    while j < n and code_only[j].isspace():
                        j += 1
                    if j + 1 < n and code_only[j] == "#" and code_only[j + 1] == "[":
                        j = find_matching_delim(code_only, j + 1, "[", "]") + 1
                        continue
                    break
                depth = 0
                saw_brace = False
                item_end = n
                while j < n:
                    c = code_only[j]
                    if c == ";" and depth == 0:
                        item_end = j + 1
                        break
                    if c == "{":
                        depth += 1
                        saw_brace = True
                    elif c == "}":
                        depth -= 1
                        if saw_brace and depth == 0:
                            item_end = j + 1
                            break
                    j += 1
                spans.append((i, item_end))
                i = item_end
                continue
            i = close_bracket + 1
            continue
        i += 1
    return spans


def mask_spans(text: str, spans: list[tuple[int, int]]) -> str:
    if not spans:
        return text
    chars = list(text)
    for start, end in spans:
        for idx in range(start, min(end, len(chars))):
            if chars[idx] != "\n":
                chars[idx] = " "
    return "".join(chars)


def strip_cfg_test_items(scanned: ScannedRust) -> ScannedRust:
    spans = find_cfg_test_spans(scanned.code_only)
    if not spans:
        return scanned

    def inside_test(pos: int) -> bool:
        return any(start <= pos < end for start, end in spans)

    return ScannedRust(
        raw=mask_spans(scanned.raw, spans),
        code_only=mask_spans(scanned.code_only, spans),
        no_comments=mask_spans(scanned.no_comments, spans),
        strings=tuple(s for s in scanned.strings if not inside_test(s.start)),
    )


def check_serde_json_value(label: str, scanned: ScannedRust) -> list[str]:
    violations: list[str] = []
    code = scanned.code_only

    for m in SERDE_DIRECT_RE.finditer(code):
        line = line_number_at(code, m.start())
        violations.append(f"{label}:{line}: forbidden serde_json value API `{m.group(0).strip()}`")

    for m in JSON_MACRO_RE.finditer(code):
        line = line_number_at(code, m.start())
        violations.append(f"{label}:{line}: forbidden `json!` macro")

    for m in SERDE_USE_RE.finditer(code):
        stmt = m.group(0)
        line = line_number_at(code, m.start())
        if "*" in stmt:
            violations.append(f"{label}:{line}: forbidden glob import `{stmt.strip()}`")
            continue
        after = stmt[stmt.find("serde_json") + len("serde_json") :]
        if SERDE_FORBIDDEN_TOKEN_RE.search(after):
            violations.append(
                f"{label}:{line}: forbidden serde_json import `{re.sub(r'\s+', ' ', stmt).strip()}`"
            )

    for m in SERDE_ALIAS_RE.finditer(code):
        alias = m.group(1)
        alias_re = re.compile(
            r"\b" + re.escape(alias) + r"\s*::\s*(?:" + "|".join(FORBIDDEN_SERDE_JSON_ITEMS) + r")\b"
        )
        for am in alias_re.finditer(code):
            line = line_number_at(code, am.start())
            violations.append(
                f"{label}:{line}: forbidden aliased serde_json value API `{am.group(0).strip()}`"
            )

    return violations


def check_unsafe_code(label: str, scanned: ScannedRust) -> list[str]:
    violations: list[str] = []
    code = scanned.code_only
    for m in UNSAFE_RE.finditer(code):
        line = line_number_at(code, m.start())
        violations.append(f"{label}:{line}: forbidden `unsafe` construct `{m.group(0).strip()}`")
    return violations


def check_denied_lint_allows(label: str, non_test: ScannedRust) -> list[str]:
    violations: list[str] = []
    code = non_test.code_only
    n = len(code)
    i = 0
    while i < n - 1:
        if code[i] == "#" and (
            code[i + 1] == "[" or (i + 2 < n and code[i + 1] == "!" and code[i + 2] == "[")
        ):
            open_b = i + 1 if code[i + 1] == "[" else i + 2
            close_b = find_matching_delim(code, open_b, "[", "]")
            attr_body = code[open_b + 1 : close_b]
            for m in ALLOW_OR_EXPECT_RE.finditer(attr_body):
                paren_open = m.end() - 1
                paren_close = find_matching_delim(attr_body, paren_open, "(", ")")
                args = attr_body[paren_open + 1 : paren_close]
                lint_match = DENIED_LINT_RE.search(args)
                if lint_match:
                    line = line_number_at(code, i)
                    violations.append(
                        f"{label}:{line}: forbidden lint suppression for `{lint_match.group(0).strip()}`"
                    )
            i = close_b + 1
            continue
        i += 1
    return violations


def check_sanitization(label: str, non_test: ScannedRust) -> list[str]:
    violations: list[str] = []

    for m in SHELL_COMMAND_RE.finditer(non_test.no_comments):
        line = line_number_at(non_test.no_comments, m.start())
        violations.append(f"{label}:{line}: forbidden shell invocation `{m.group(0).strip()}`")

    for lit in non_test.strings:
        pm = LOCAL_PATH_RE.search(lit.content)
        if pm:
            violations.append(
                f"{label}:{lit.line}: forbidden hardcoded local path `{pm.group(0)}`"
            )

    for kind, pattern in SECRET_PATTERNS:
        for m in pattern.finditer(non_test.raw):
            line = line_number_at(non_test.raw, m.start())
            violations.append(f"{label}:{line}: forbidden credential pattern `{kind}`")

    return violations


def check_line_limit(label: str, text: str) -> list[str]:
    lines = count_logical_lines(text)
    if lines >= MAX_LINES:
        return [f"{label}: {lines} logical lines (must be < {MAX_LINES})"]
    return []


def is_test_only_src_file(path: pathlib.Path) -> bool:
    return path.name == "tests.rs" or path.name.endswith("_tests.rs")


def run_self_tests() -> list[str]:
    failures: list[str] = []

    def expect_hit(name: str, hits: list[str]) -> None:
        if not hits:
            failures.append(f"self-test FAILED (expected violation): {name}")

    def expect_clean(name: str, hits: list[str]) -> None:
        if hits:
            failures.append(f"self-test FAILED (unexpected violation): {name} -> {hits}")

    serde_bad = [
        ("direct Value", "fn f(v: serde_json::Value) {}"),
        ("direct Map", "fn f(m: serde_json::Map<String, i32>) {}"),
        ("direct Number", "fn f(n: serde_json::Number) {}"),
        ("to_value", "fn f() { let _ = serde_json::to_value(1); }"),
        ("from_value", "fn f() { let _ = serde_json::from_value::<i32>(x); }"),
        ("value submodule", "use serde_json::value::Index;"),
        ("map submodule", "use serde_json::map::Entry;"),
        ("json macro", "fn f() { let _ = json!({\"a\": 1}); }"),
        ("multiline use", "use serde_json::{\n    to_string,\n    Value as JVal,\n};"),
        ("aliased use", "use serde_json as sj;\nfn f(v: sj::Value) {}"),
        ("glob use", "use serde_json::*;"),
    ]
    for name, snippet in serde_bad:
        expect_hit(f"serde/{name}", check_serde_json_value("<self>", scan_rust(snippet)))

    serde_ok = [
        ("to_string", "fn f() { let _ = serde_json::to_string(&1); }"),
        ("comment mention", "// serde_json::Value json!({})"),
        ("string mention", 'const S: &str = "serde_json::Value json!({})";'),
    ]
    for name, snippet in serde_ok:
        expect_clean(f"serde-ok/{name}", check_serde_json_value("<self>", scan_rust(snippet)))

    expect_hit("lines/1000", check_line_limit("<self>", "a\n" * 1000))
    expect_clean("lines/999", check_line_limit("<self>", "a\n" * 999))

    for name, snippet in [
        ("block", "fn f() { unsafe { do_thing(); } }"),
        ("fn", "unsafe fn f() {}"),
        ("impl", "unsafe impl Send for Foo {}"),
        ("trait", "unsafe trait Bar {}"),
        ("extern", 'unsafe extern "C" { fn x(); }'),
    ]:
        expect_hit(f"unsafe/{name}", check_unsafe_code("<self>", scan_rust(snippet)))

    for name, snippet in [
        ("string literal", 'const K: &str = "unsafe";'),
        ("raw string", 'const K: &str = r#"unsafe { }"#;'),
        ("comment", "// unsafe fn f() {}\n/* unsafe { /* nested */ } */"),
        ("forbid attr", "#![forbid(unsafe_code)]"),
    ]:
        expect_clean(f"unsafe-ok/{name}", check_unsafe_code("<self>", scan_rust(snippet)))

    for name, snippet in [
        ("outer allow", "#[allow(clippy::unwrap_used)]\nfn f() {}"),
        ("inner allow", "#![allow(clippy::expect_used)]"),
        ("expect attr", '#[expect(clippy::panic, reason = "nope")]\nfn f() {}'),
        ("multiline allow", "#[allow(\n    clippy::print_stdout,\n)]\nfn f() {}"),
        ("cfg_attr allow", "#[cfg_attr(not(test), allow(clippy::disallowed_methods))]\nfn f() {}"),
        ("bare unsafe_code", "#[allow(unsafe_code)]\nfn f() {}"),
        (
            "after mod tests decl",
            "#[cfg(test)]\nmod tests;\n#[allow(clippy::unwrap_used)]\nfn prod() {}",
        ),
    ]:
        non_test = strip_cfg_test_items(scan_rust(snippet))
        expect_hit(f"allow/{name}", check_denied_lint_allows("<self>", non_test))

    for name, snippet in [
        ("too_many_arguments", "#[allow(clippy::too_many_arguments)]\nfn f() {}"),
        (
            "inside cfg(test) mod",
            "#[cfg(test)]\nmod tests {\n    #[allow(clippy::unwrap_used)]\n    fn t() {}\n}",
        ),
    ]:
        non_test = strip_cfg_test_items(scan_rust(snippet))
        expect_clean(f"allow-ok/{name}", check_denied_lint_allows("<self>", non_test))

    fake_sk = "sk-" + "proj-" + ("a" * 24)
    fake_ghp = "ghp_" + ("B" * 36)
    fake_aws = "AKIA" + "IOSFODNN7EXAMPLE"
    fake_pem = "-----BEGIN " + "RSA PRIVATE KEY-----"
    fake_bearer = "Bearer " + ("token12345" * 3)

    for name, snippet in [
        ("shell sh", 'fn f() { let _ = Command::new("sh"); }'),
        ("shell bash", 'fn f() { let _ = std::process::Command::new("bash"); }'),
        ("shell zsh", 'fn f() { let _ = Command::new("/bin/zsh"); }'),
        ("shell cmd", 'fn f() { let _ = Command::new("cmd"); }'),
        ("shell powershell", 'fn f() { let _ = Command::new("powershell"); }'),
        ("path /tmp/", 'const P: &str = "/tmp/scratch.fig";'),
        ("path /home/", 'const P: &str = "/home/alice/work";'),
        ("path /Users/", 'const P: &str = "/Users/bob/work";'),
        ("path C:\\Users\\", r'const P: &str = "C:\\Users\\carol\\work";'),
        ("raw path C:\\Users\\", 'const P: &str = r"C:\\Users\\dave\\work";'),
        ("secret sk-", f'const K: &str = "{fake_sk}";'),
        ("secret ghp_", f'const K: &str = "{fake_ghp}";'),
        ("secret AKIA", f'const K: &str = "{fake_aws}";'),
        ("secret PEM", f'const K: &str = "{fake_pem}";'),
        ("secret Bearer", f'const K: &str = "{fake_bearer}";'),
    ]:
        non_test = strip_cfg_test_items(scan_rust(snippet))
        expect_hit(f"sanitize/{name}", check_sanitization("<self>", non_test))

    for name, snippet in [
        ("mask-type and flask", 'const A: &str = "mask-type:luminance"; const B: &str = "flask-conical";'),
        ("setsid command", "fn f(bin: &str) { let _ = Command::new(bin); }"),
        ("commented shell", '// Command::new("sh");'),
        (
            "path inside cfg(test)",
            '#[cfg(test)]\nmod tests {\n    const P: &str = "/tmp/test.fig";\n}',
        ),
    ]:
        non_test = strip_cfg_test_items(scan_rust(snippet))
        expect_clean(f"sanitize-ok/{name}", check_sanitization("<self>", non_test))

    return failures


def main() -> int:
    repo_root = pathlib.Path(__file__).resolve().parent.parent
    src_dir = repo_root / "src"
    tests_dir = repo_root / "tests"

    if not src_dir.is_dir() or not tests_dir.is_dir():
        print(f"ERROR: expected src/ and tests/ under {repo_root}", file=sys.stderr)
        return 1

    self_test_failures = run_self_tests()
    if self_test_failures:
        for msg in self_test_failures:
            print(f"ERROR: {msg}", file=sys.stderr)
        return 1

    violations: list[str] = []
    src_files = sorted(src_dir.rglob("*.rs"))
    test_files = sorted(tests_dir.rglob("*.rs"))

    if not src_files:
        print("ERROR: no .rs files found under src/", file=sys.stderr)
        return 1

    for path in src_files:
        rel = path.relative_to(repo_root).as_posix()
        text = path.read_text(encoding="utf-8")
        scanned = scan_rust(text)

        violations.extend(check_line_limit(rel, text))
        violations.extend(check_serde_json_value(rel, scanned))
        violations.extend(check_unsafe_code(rel, scanned))

        if not is_test_only_src_file(path):
            non_test = strip_cfg_test_items(scanned)
            violations.extend(check_denied_lint_allows(rel, non_test))
            violations.extend(check_sanitization(rel, non_test))

    for path in test_files:
        rel = path.relative_to(repo_root).as_posix()
        text = path.read_text(encoding="utf-8")
        violations.extend(check_line_limit(rel, text))

    if violations:
        print(f"ERROR: hardening lint check failed with {len(violations)} violation(s):", file=sys.stderr)
        for v in violations:
            print(f"  - {v}", file=sys.stderr)
        return 1

    mode = "-O" if not __debug__ else "default"
    print(
        f"OK ({mode}): self-tests passed; audited {len(src_files)} src/*.rs and {len(test_files)} tests/*.rs "
        f"(0 serde_json::Value, 0 >=1000L, 0 unsafe, 0 denied-lint allows, 0 sanitization hits)"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
