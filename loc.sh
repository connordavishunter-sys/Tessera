#!/usr/bin/env bash
# Count the project's lines of code: by language and by area.
#
# Counts the files git knows about (committed, or new and not ignored), so
# build output and anything in .gitignore stay out. Binary files and lock
# files are left out; so are the docs (*.md) and third_party/ (uACPI, kept
# unchanged), which get a line each at the end.
#
#   ./loc.sh            the tables
#   ./loc.sh --files    also every file, longest first

set -euo pipefail
cd "$(dirname "$0")"

show_files=0
[[ "${1:-}" == "--files" ]] && show_files=1

# The language a path is written in, or nothing to skip it.
lang() {
    case "$1" in
        *.rs) echo Rust ;;
        *.py) echo Python ;;
        *.c|*.h) echo C ;;
        *.s|*.S|*.asm) echo Assembly ;;
        *.wat) echo WebAssembly-text ;;
        *.asl) echo ACPI-ASL ;;
        *.ld) echo Linker-script ;;
        Makefile|*/Makefile|*.mk|*.kconfig|*.toml) echo Build ;;
        initrd/etc/*) echo Config ;;
        *.md) echo Docs ;;  # counted apart, not code
        *) ;;
    esac
}

# Lines, and lines that aren't blank, of one file.
count() {
    awk 'NF { code++ } END { print NR, code + 0 }' "$1"
}

declare -A l_lines l_code l_files a_lines a_code a_files
third_lines=0 third_code=0 third_files=0
docs_lines=0 docs_code=0 docs_files=0
total_lines=0 total_code=0 total_files=0
per_file=()

while IFS= read -r -d '' f; do
    [[ -f "$f" ]] || continue
    case "$f" in *.lock) continue ;; esac
    lg=$(lang "$f")
    [[ -n "$lg" ]] || continue
    read -r n c < <(count "$f")
    if [[ "$f" == third_party/* ]]; then
        third_lines=$((third_lines + n)) third_code=$((third_code + c)) third_files=$((third_files + 1))
        continue
    fi
    if [[ "$lg" == Docs ]]; then
        docs_lines=$((docs_lines + n)) docs_code=$((docs_code + c)) docs_files=$((docs_files + 1))
        continue
    fi
    area=${f%%/*}
    [[ "$area" == "$f" ]] && area="(top level)"
    # user/ and lib/ by what is inside them: user/drivers, lib/hw...
    if [[ "$f" == user/*/* || "$f" == lib/*/* ]]; then
        rest=${f#*/}
        area="$area/${rest%%/*}"
    fi
    l_lines[$lg]=$(( ${l_lines[$lg]:-0} + n )); l_code[$lg]=$(( ${l_code[$lg]:-0} + c )); l_files[$lg]=$(( ${l_files[$lg]:-0} + 1 ))
    a_lines[$area]=$(( ${a_lines[$area]:-0} + n )); a_code[$area]=$(( ${a_code[$area]:-0} + c )); a_files[$area]=$(( ${a_files[$area]:-0} + 1 ))
    total_lines=$((total_lines + n)) total_code=$((total_code + c)) total_files=$((total_files + 1))
    per_file+=("$n $f")
done < <(git ls-files -z --cached --others --exclude-standard)

table() {
    local -n lines=$1 code=$2 files=$3
    local title=$4
    printf '\n%-22s %8s %8s %6s\n' "$title" lines "non-blank" files
    for k in "${!lines[@]}"; do
        printf '%-22s %8d %8d %6d\n' "$k" "${lines[$k]}" "${code[$k]}" "${files[$k]}"
    done | sort -k2 -rn
}

echo "kiln: lines of code (files git tracks or would add; build output, docs and third_party/ left out)"
table l_lines l_code l_files "by language"
table a_lines a_code a_files "by area"
printf '\n%-22s %8d %8d %6d\n' "total" "$total_lines" "$total_code" "$total_files"
printf '%-22s %8d %8d %6d\n' "docs (*.md)" "$docs_lines" "$docs_code" "$docs_files"
printf '%-22s %8d %8d %6d\n' "third_party/ (uACPI)" "$third_lines" "$third_code" "$third_files"

if (( show_files )); then
    echo
    printf '%s\n' "${per_file[@]}" | sort -rn | awk '{ printf "%8d  %s\n", $1, $2 }'
fi
