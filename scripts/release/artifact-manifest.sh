#!/usr/bin/env bash
# Manifests for the release workflow's artifacts (.github/workflows/publish-npm.yml).
#
#   scripts/release/artifact-manifest.sh write DIR [FILE...]
#       Writes DIR/MANIFEST.sha256: one line per file, "SHA256  SIZE  PATH" (PATH relative to DIR),
#       then the line "# end COUNT" (a manifest cut short by an early-ended download lacks it).
#       With no FILE, every file under DIR (symbolic links followed, as the upload does).
#       Run in the producing job, in the directory the job uploads.
#
#   scripts/release/artifact-manifest.sh verify [--shared] NAME=DIR ...
#       Checks every DIR against its MANIFEST.sha256: the manifest exists, every listed file is
#       present with the listed size and sha256, the manifest is complete (its "# end" line) and,
#       unless --shared (which applies to the specs after it: DIR also holds other artifacts' files,
#       so extra files cannot be told apart), DIR holds no file the manifest does not list.
#       Reports every failure (artifact NAME and the file), then exits 1.
#       Run in the consuming job, right after the downloads: an artifact download that ends early
#       does not fail by itself.
#
# Portable: macOS (shasum, bash 3.2) and Linux (sha256sum or shasum).
set -euo pipefail
export LC_ALL=C

MANIFEST=MANIFEST.sha256

die() {
    echo "error: $*" >&2
    exit 2
}

sha256_of() {
    if command -v shasum >/dev/null 2>&1; then
        shasum -a 256 -- "$1" | cut -d' ' -f1
    elif command -v sha256sum >/dev/null 2>&1; then
        sha256sum -- "$1" | cut -d' ' -f1
    else
        die "neither shasum nor sha256sum is installed"
    fi
}

size_of() {
    wc -c < "$1" | tr -d '[:space:]'
}

# A path the manifest format can carry: relative, no "..", no line break or tab, no space at either end.
check_path() {
    case "$1" in
        '' | /* | ../* | */../* | */.. | ..) return 1 ;;
    esac
    case "$1" in
        *$'\n'* | *$'\t'* | ' '* | *' ') return 1 ;;
    esac
    return 0
}

# Files under the current directory as relative paths, the manifest itself excluded.
list_files() {
    find -L . -type f | sed 's|^\./||' | grep -vx "$MANIFEST" | sort || true
}

write_manifest() {
    local dir="${1:?usage: $0 write DIR [FILE...]}" file sha size tmp list count
    shift
    [[ -d "$dir" ]] || die "$dir is not a directory"
    cd "$dir"
    tmp="$(mktemp)"
    list="$(mktemp)"
    trap "rm -f '$tmp' '$list'" EXIT
    if [[ $# -gt 0 ]]; then
        printf '%s\n' "$@" | sed 's|^\./||' | sort -u > "$list"
    else
        list_files > "$list"
    fi
    [[ -s "$list" ]] || die "no files to list in $dir"
    while IFS= read -r file; do
        check_path "$file" || die "cannot list '$file': not a plain relative path"
        [[ "$file" != "$MANIFEST" ]] || die "$MANIFEST lists itself"
        [[ -f "$file" ]] || die "$dir/$file is not a file"
        sha="$(sha256_of "$file")"
        size="$(size_of "$file")"
        printf '%s  %s  %s\n' "$sha" "$size" "$file" >> "$tmp"
    done < "$list"
    count="$(wc -l < "$tmp" | tr -d '[:space:]')"
    echo "# end $count" >> "$tmp"
    cp "$tmp" "$MANIFEST"
    echo "wrote $dir/$MANIFEST: $count files"
}

failures=0
failed_names=''

fail() {
    local name="$1"
    shift
    if [[ "${GITHUB_ACTIONS:-}" == true ]]; then
        echo "::error title=Artifact $name::$*"
    fi
    echo "FAIL artifact $name: $*" >&2
    failures=$((failures + 1))
    case " $failed_names " in
        *" $name "*) ;;
        *) failed_names="$failed_names $name" ;;
    esac
}

# verify_one NAME DIR shared(true|false)
verify_one() {
    local name="$1" dir="$2" shared="$3" before="$failures"
    local sha size file want_sha want_size line=0 count=0 bytes=0 listed extra end=
    if [[ ! -d "$dir" ]]; then
        fail "$name" "directory $dir does not exist: the download left nothing"
        return
    fi
    if [[ ! -f "$dir/$MANIFEST" ]]; then
        fail "$name" "$dir/$MANIFEST is missing: not downloaded completely, or the producing job wrote none"
        return
    fi
    listed="$(mktemp)"
    while read -r want_sha want_size file; do
        line=$((line + 1))
        if [[ -z "$want_sha" ]]; then
            continue
        fi
        if [[ -n "$end" ]]; then
            fail "$name" "$dir/$MANIFEST line $line is after its end line"
            continue
        fi
        if [[ "$want_sha" == '#' && "$want_size" == end && "$file" =~ ^[0-9]+$ ]]; then
            end="$file"
            continue
        fi
        if [[ ! "$want_sha" =~ ^[0-9a-f]{64}$ || ! "$want_size" =~ ^[0-9]+$ ]] || ! check_path "$file"; then
            fail "$name" "$dir/$MANIFEST line $line is malformed"
            continue
        fi
        printf '%s\n' "$file" >> "$listed"
        count=$((count + 1))
        if [[ ! -f "$dir/$file" ]]; then
            fail "$name" "$file is missing (manifest: $want_size bytes)"
            continue
        fi
        size="$(size_of "$dir/$file")"
        if [[ "$size" != "$want_size" ]]; then
            fail "$name" "$file has $size bytes, manifest says $want_size (truncated?)"
            continue
        fi
        sha="$(sha256_of "$dir/$file")"
        if [[ "$sha" != "$want_sha" ]]; then
            fail "$name" "$file has the right size ($size bytes) but sha256 $sha, manifest says $want_sha"
            continue
        fi
        bytes=$((bytes + size))
    done < "$dir/$MANIFEST"
    if [[ -z "$end" ]]; then
        fail "$name" "$dir/$MANIFEST has no end line: it was cut short"
    elif [[ "$end" != "$count" ]]; then
        fail "$name" "$dir/$MANIFEST says $end files, lists $count"
    elif [[ "$count" -eq 0 ]]; then
        fail "$name" "$dir/$MANIFEST lists no files"
    fi
    if [[ "$shared" == false ]]; then
        sort -u "$listed" -o "$listed"
        extra="$(cd "$dir" && list_files | comm -13 "$listed" -)"
        if [[ -n "$extra" ]]; then
            while IFS= read -r file; do
                fail "$name" "$file is in the download but not in the manifest ($(size_of "$dir/$file") bytes)"
            done <<< "$extra"
        fi
    fi
    rm -f "$listed"
    if [[ "$failures" -eq "$before" ]]; then
        echo "ok   artifact $name: $count files, $bytes bytes, sha256 verified ($dir)"
    fi
}

verify_all() {
    local shared=false spec
    [[ $# -gt 0 ]] || die "usage: $0 verify [--shared] NAME=DIR ..."
    for spec in "$@"; do
        case "$spec" in
            --shared) shared=true ;;
            *=*) verify_one "${spec%%=*}" "${spec#*=}" "$shared" ;;
            *) die "bad argument '$spec': want NAME=DIR" ;;
        esac
    done
    if [[ "$failures" -gt 0 ]]; then
        echo "error: $failures problem(s) in:$failed_names" >&2
        exit 1
    fi
}

command="${1:-}"
[[ $# -gt 0 ]] && shift
case "$command" in
    write) write_manifest "$@" ;;
    verify) verify_all "$@" ;;
    *) die "usage: $0 write DIR [FILE...] | verify [--shared] NAME=DIR ..." ;;
esac
