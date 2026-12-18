#!/bin/sh
# asv install_command: install the luna_model release of a tagged commit from PyPI.
# Usage: install-release.sh <repo dir> <commit>
# Untagged commits fail on purpose, so asv only records results for releases.
set -eu
tag=$(git -C "$1" describe --tags --exact-match --match 'v[0-9]*' "$2")
python -m pip install --only-binary luna_model "luna_model==${tag#v}"
