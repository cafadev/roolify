#!/usr/bin/env bash
# Vendor Coolify's compose templates and their logos (Apache-2.0) at a pinned
# commit. Each logo is saved under its base name in assets/catalog/logos/,
# which is the name the panel serves it by.
# Usage: scripts/vendor-templates.sh <coolify commit sha>
set -euo pipefail
sha=${1:?usage: vendor-templates.sh <coolify commit sha>}
root=$(cd "$(dirname "$0")/.." && pwd)
raw="https://raw.githubusercontent.com/coollabsio/coolify/$sha"
json="$root/assets/catalog/coolify-templates.json"
logos="$root/assets/catalog/logos"

curl -fsSL "$raw/templates/service-templates.json" -o "$json"
printf '%s\n' "$sha" > "$root/assets/catalog/COOLIFY_COMMIT"
echo "vendored coolify templates at $sha"

rm -rf "$logos"
mkdir -p "$logos"
missing=0
while read -r path; do
  if ! curl -fsSL "$raw/public/$path" -o "$logos/$(basename "$path")"; then
    rm -f "$logos/$(basename "$path")"
    echo "missing logo: $path"
    missing=$((missing + 1))
  fi
done < <(jq -r '[.[].logo // empty] | unique | .[]' "$json")

# The logos are embedded in the binary: past ~6 MB, drop the heavy ones and
# let those templates show the letter placeholder.
total=$(cat "$logos"/* | wc -c | tr -d ' ')
skipped=0
if [ "$total" -gt 6000000 ]; then
  while read -r f; do
    echo "skipped logo over 150 KB: $(basename "$f") ($(wc -c < "$f" | tr -d " ") bytes)"
    rm -f "$f"
    skipped=$((skipped + 1))
  done < <(find "$logos" -type f -size +150k)
fi
echo "vendored $(find "$logos" -type f | wc -l | tr -d ' ') logos," \
  "$(cat "$logos"/* | wc -c | tr -d ' ') bytes (was $total)," \
  "$missing missing, $skipped skipped"
