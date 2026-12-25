#!/usr/bin/env bash
# Creates a throwaway clone of Breizh Craft S2 with a merge conflict and a few
# changes. The source repository is left untouched.
set -euo pipefail

usage='Usage: prepare-demo.sh <pack repository> <demo folder to create>'
source=${1:?$usage}
demo=${2:?$usage}
here=$(cd "$(dirname "$0")/.." && pwd)

if [[ -e $demo ]]; then
  echo "$demo already exists: delete it or choose another folder." >&2
  exit 1
fi

git clone -q --no-hardlinks "$source" "$demo"
cd "$demo"
git remote remove origin
git config user.name "Demo"
git config user.email "demo@example.invalid"
git config commit.gpgsign false
git config core.hooksPath /dev/null

script=kubejs/server_scripts/bronze_unification.js
base=$(git rev-parse --abbrev-ref HEAD)

git switch -q -c teammate
sed -i "s/Item.of(MM_BRONZE, 2), \['#c:ingots\/copper', '#c:ingots\/tin'\]/Item.of(MM_BRONZE, 3), ['#c:ingots\/copper', '#c:ingots\/copper', '#c:ingots\/tin']/" $script
git commit -qam "Bronze: 3 ingots instead of 2"

git switch -q "$base"
sed -i "s/^    \.heated()/    .superheated()/; s/Item.of(MM_BRONZE, 2), \[/Item.of(MM_BRONZE, 4), [/" $script
git commit -qam "Bronze: superheated burner"

git merge teammate >/dev/null 2>&1 || true
# Fails if the merge did not produce the expected conflict.
git ls-files -u --error-unmatch $script >/dev/null

sed -i 's/^\(\s*\)event.remove/\1\/\/ disabled\n\1event.remove/' kubejs/server_scripts/create/recipies.js
printf '// New script\n' > kubejs/server_scripts/new_script.js

if [[ ! -e .probe ]]; then
  cp -r "$here/fixtures/probe-example" .probe
fi
echo "Demo ready: $demo"
