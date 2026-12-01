#!/usr/bin/env bash
# Test for artifact-manifest.sh: builds artifact directory trees by hand, in a temporary
# directory, and runs the script against them.
#
#   scripts/release/artifact-manifest.test.sh
set -euo pipefail

script="$(cd "$(dirname "$0")" && pwd)/artifact-manifest.sh"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
passed=0

# A fresh tree of three artifacts: arm64/ (flat), jsc/ (nested) and release-in/ (shared:
# holds the npm tarball and, in the workflow, the other artifacts' directories).
fresh() {
    rm -rf "${work:?}/t"
    mkdir -p "$work/t/arm64" "$work/t/jsc/lib" "$work/t/jsc/inputs" "$work/t/shared/sub"
    head -c 100000 /dev/urandom > "$work/t/arm64/pyro"
    printf 'comparator\n' > "$work/t/arm64/pyro-snapshot-compare"
    printf 'archive bytes' > "$work/t/jsc/lib/libJavaScriptCore.a"
    printf 'abc123\n' > "$work/t/jsc/inputs/REVISION"
    printf 'a name with spaces' > "$work/t/jsc/inputs/two words.txt"
    printf 'tarball' > "$work/t/shared/povio-pyro-1.0.0.tgz"
    printf 'unrelated' > "$work/t/shared/sub/other"
    "$script" write "$work/t/arm64" > /dev/null
    "$script" write "$work/t/jsc" > /dev/null
    "$script" write "$work/t/shared" povio-pyro-1.0.0.tgz > /dev/null
}

# add_line FILE LINE: LINE becomes the last entry of a manifest, before its end line.
add_line() {
    local end
    end="$(tail -1 "$1")"
    sed '$d' "$1" > "$1.new"
    printf '%s\n%s\n' "$2" "$end" >> "$1.new"
    mv "$1.new" "$1"
}

verify_all() {
    "$script" verify arm64="$work/t/arm64" jsc="$work/t/jsc" --shared npm-package="$work/t/shared" > "$work/out" 2> "$work/err"
}

expect_pass() {
    local what="$1"
    if ! verify_all; then
        echo "FAIL: $what: expected success, got:" >&2
        cat "$work/err" >&2
        exit 1
    fi
    passed=$((passed + 1))
    echo "ok: $what"
}

# expect_fail WHAT PATTERN...: verification fails and stderr matches every PATTERN.
expect_fail() {
    local what="$1" pattern
    shift
    if verify_all; then
        echo "FAIL: $what: expected failure, verification passed" >&2
        exit 1
    fi
    for pattern in "$@"; do
        if ! grep -q -- "$pattern" "$work/err"; then
            echo "FAIL: $what: stderr lacks '$pattern':" >&2
            cat "$work/err" >&2
            exit 1
        fi
    done
    passed=$((passed + 1))
    echo "ok: $what"
}

fresh
expect_pass "a complete tree passes"
grep -q 'ok   artifact arm64: 2 files' "$work/out"
grep -q 'ok   artifact jsc: 3 files' "$work/out"
grep -q 'ok   artifact npm-package: 1 files' "$work/out"

fresh
rm "$work/t/arm64/pyro"
expect_fail "a missing file" 'FAIL artifact arm64: pyro is missing' 'problem(s) in: arm64'

fresh
head -c 60000 "$work/t/arm64/pyro" > "$work/t/arm64/pyro.cut"
mv "$work/t/arm64/pyro.cut" "$work/t/arm64/pyro"
expect_fail "a truncated file" 'FAIL artifact arm64: pyro has 60000 bytes, manifest says 100000'

fresh
: > "$work/t/jsc/lib/libJavaScriptCore.a"
expect_fail "a file truncated to zero bytes" 'FAIL artifact jsc: lib/libJavaScriptCore.a has 0 bytes, manifest says 13'

fresh
printf 'archive byteX' > "$work/t/jsc/lib/libJavaScriptCore.a"
expect_fail "same size, other content" 'FAIL artifact jsc: lib/libJavaScriptCore.a has the right size (13 bytes) but sha256'

fresh
: > "$work/t/arm64/extra-empty"
expect_fail "an extra zero-byte file" 'FAIL artifact arm64: extra-empty is in the download but not in the manifest (0 bytes)'

fresh
: > "$work/t/shared/extra-empty"
expect_pass "an extra file in a --shared directory is not checked"

fresh
rm "$work/t/shared/povio-pyro-1.0.0.tgz"
expect_fail "a missing file in a --shared directory" 'FAIL artifact npm-package: povio-pyro-1.0.0.tgz is missing'

fresh
rm "$work/t/jsc/MANIFEST.sha256"
expect_fail "a missing manifest" 'FAIL artifact jsc: .*MANIFEST.sha256 is missing'

fresh
rm -rf "$work/t/jsc"
expect_fail "a missing directory" 'FAIL artifact jsc: directory .* does not exist'

fresh
: > "$work/t/arm64/MANIFEST.sha256"
expect_fail "an empty manifest" 'FAIL artifact arm64: .*has no end line'

fresh
printf '# end 0\n' > "$work/t/arm64/MANIFEST.sha256"
expect_fail "a manifest listing nothing" 'FAIL artifact arm64: .*lists no files'

fresh
head -1 "$work/t/arm64/MANIFEST.sha256" > "$work/t/arm64/MANIFEST.cut"
mv "$work/t/arm64/MANIFEST.cut" "$work/t/arm64/MANIFEST.sha256"
rm "$work/t/arm64/pyro-snapshot-compare"
expect_fail "a manifest cut short" 'FAIL artifact arm64: .*MANIFEST.sha256 has no end line: it was cut short'

fresh
sed '2d' "$work/t/arm64/MANIFEST.sha256" > "$work/t/arm64/MANIFEST.new"
mv "$work/t/arm64/MANIFEST.new" "$work/t/arm64/MANIFEST.sha256"
expect_fail "a manifest that lost an entry" 'MANIFEST.sha256 says 2 files, lists 1'

fresh
add_line "$work/t/arm64/MANIFEST.sha256" 'not a manifest line'
expect_fail "a malformed manifest line" 'FAIL artifact arm64: .*MANIFEST.sha256 line 3 is malformed'

fresh
add_line "$work/t/arm64/MANIFEST.sha256" "$(printf '0%.0s' $(seq 64))  1  ../outside"
expect_fail "a manifest path that leaves the directory" 'line 3 is malformed'

fresh
printf '%s  1  later\n' "$(printf '0%.0s' $(seq 64))" >> "$work/t/arm64/MANIFEST.sha256"
expect_fail "a line after the end line" 'line 4 is after its end line'

fresh
rm "$work/t/arm64/pyro" "$work/t/jsc/inputs/REVISION"
expect_fail "every failing artifact is reported" 'FAIL artifact arm64: pyro is missing' 'FAIL artifact jsc: inputs/REVISION is missing' 'problem(s) in: arm64 jsc'

fresh
if "$script" write "$work/t/shared/sub" other nothere > /dev/null 2>&1; then
    echo "FAIL: write accepted a file that is not there" >&2
    exit 1
fi
mkdir "$work/t/empty"
if "$script" write "$work/t/empty" > /dev/null 2>&1; then
    echo "FAIL: write accepted an empty directory" >&2
    exit 1
fi
passed=$((passed + 1))
echo "ok: write refuses a missing file and an empty directory"

# The manifest does not list itself, and writing it again over an old one changes nothing.
fresh
cp "$work/t/arm64/MANIFEST.sha256" "$work/before"
"$script" write "$work/t/arm64" > /dev/null
cmp "$work/before" "$work/t/arm64/MANIFEST.sha256"
! grep -q MANIFEST "$work/t/arm64/MANIFEST.sha256"
passed=$((passed + 1))
echo "ok: the manifest does not list itself and is reproducible"

echo "$passed checks passed"
