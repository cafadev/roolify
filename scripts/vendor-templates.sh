#!/usr/bin/env bash
# Vendor Coolify's compose templates (Apache-2.0) at a pinned commit.
# Usage: scripts/vendor-templates.sh <coolify commit sha>
set -euo pipefail
sha=${1:?usage: vendor-templates.sh <coolify commit sha>}
root=$(cd "$(dirname "$0")/.." && pwd)
curl -fsSL "https://raw.githubusercontent.com/coollabsio/coolify/$sha/templates/service-templates.json" \
  -o "$root/assets/catalog/coolify-templates.json"
printf '%s\n' "$sha" > "$root/assets/catalog/COOLIFY_COMMIT"
echo "vendored coolify templates at $sha"
