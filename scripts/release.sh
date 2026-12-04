#!/bin/sh
# Publishes a release that SwiftPM can resolve by URL:
#   scripts/release.sh [--prerelease] [--dry-run] <version>
#
# It builds build/CRorkStream.xcframework, signs it when SIGNING_IDENTITY names a code signing
# identity in the keychain, zips it, and writes the zip's checksum and the version into
# Package.swift in a commit of its own. It tags that commit with the version, pushes only the
# tag, and uploads the zip as the release's asset. The branch it ran on stays as it was.
#
# --dry-run stops after the checksum and leaves Package.swift unchanged.
# Needs Xcode, rustup with the two iOS targets, and gh signed in to an account that can push tags.
set -eu

prerelease=""
dry_run=""
while [ $# -gt 1 ]; do
    case "$1" in
    --prerelease) prerelease="--prerelease" ;;
    --dry-run) dry_run=1 ;;
    *) echo "unknown option $1" >&2; exit 2 ;;
    esac
    shift
done
version="${1:?usage: scripts/release.sh [--prerelease] [--dry-run] <version>}"
if ! echo "$version" | grep -Eq '^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$'; then
    echo "$version is not a semantic version such as 1.2.3 or 1.2.3-beta.1" >&2
    exit 2
fi

root=$(cd "$(dirname "$0")/.." && pwd)
cd "$root"
if [ -z "$dry_run" ] && [ -n "$(git status --porcelain)" ]; then
    echo "commit or stash your changes first" >&2
    exit 1
fi

scripts/build-xcframework.sh
framework=build/CRorkStream.xcframework
zip=build/CRorkStream.xcframework.zip
if [ -n "${SIGNING_IDENTITY:-}" ]; then
    codesign --timestamp --sign "$SIGNING_IDENTITY" "$framework"
    codesign --verify --verbose "$framework"
else
    echo "SIGNING_IDENTITY is not set, so the xcframework is not signed"
fi
rm -f "$zip"
ditto -c -k --norsrc --noextattr --noacl --keepParent "$framework" "$zip"
checksum=$(xcrun swift package compute-checksum "$zip")
echo "version $version, checksum $checksum"
if [ -n "$dry_run" ]; then
    exit 0
fi

branch=$(git rev-parse --abbrev-ref HEAD)
git switch --quiet --detach
trap 'git switch --quiet "$branch"' EXIT
sed -i '' "s/^let release = (version: \"[^\"]*\", checksum: \"[^\"]*\")$/let release = (version: \"$version\", checksum: \"$checksum\")/" Package.swift
grep -q "version: \"$version\", checksum: \"$checksum\"" Package.swift
git commit --quiet -m "release: $version" Package.swift
git tag -a "$version" -m "$version"
git push origin "refs/tags/$version"
# shellcheck disable=SC2086
gh release create "$version" "$zip" --verify-tag --title "$version" --generate-notes $prerelease
