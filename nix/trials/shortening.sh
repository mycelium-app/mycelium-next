set -eu
cd "$(dirname "$0")/../.."
if [ "$#" -eq 0 ]; then
    home=$(mktemp -d)
    trap 'rm -rf "$home"' EXIT
    mkdir "$home/work"
    chat=$(cat nix/trials/shortening.txt)
    request=$(sed -n '/const SUMMARY_REQUEST:/,/only\.";$/p' crates/runtime_harness/src/summary.rs |
        sed '1s/^[^"]*"//;$s/";$//;s/\\$//' | tr -d '\n')
    test -n "$request"
    cd "$home/work"
    env -i HOME="$home" PATH="$PATH" timeout 100 opencode run --standalone \
        --model opencode/deepseek-v4.1-flash-free "$chat

$request" > "$home/summary"
    set -- "$home/summary"
fi
failed=0
for fact in atlas 'first column|column (one|1)|1st column' ring_id 0042 UTC Pip census.tsv rejected.tsv 414 417 'Willow census' './check --all > check.log'; do
    if ! grep -Eiq "$fact" "$1"; then
        printf 'Missing %s\n' "$fact" >&2
        failed=1
    fi
done
if grep -q '/tmp/' "$1"; then
    echo 'Added a temporary path' >&2
    failed=1
fi
cat "$1"
exit "$failed"
