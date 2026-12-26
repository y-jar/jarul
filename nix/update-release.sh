#!/usr/bin/env bash
# Refresh nix/release.nix from a published jarul git tag, so the `jarul-bin`
# package has a matching hash for remote users of the flake.
#
# `jarul-bin` builds the source tarball of a tag (GitHub's auto-generated
# `archive/refs/tags/vX.Y.Z.tar.gz`) with `fetchzip`, which hashes the
# *unpacked* tree. This script computes the hash the same way
# (`nix store prefetch-file --unpack`), so the two always agree.
#
# It only edits nix/release.nix: no commit, no push, no pull request. Review the
# diff, then commit and push.
#
# Run it through the flake (the `--` hands the flags to this script instead of
# to `nix run`):
#
#   nix run .#update-release -- -h
#   nix run .#update-release            # newest v*.*.* tag on GitHub
#   nix run .#update-release -- 0.1.2   # a specific version
#   nix run .#update-release -- -v 0.1.2
set -euo pipefail

repo="y-jar/jarul"
release_file="nix/release.nix"
# jarul uses plain semantic versions: digits and dots, three parts (0.1.2).
version_re='^[0-9]+\.[0-9]+\.[0-9]+$'

usage() {
  cat <<'USAGE'
update-release: refresh nix/release.nix from a published jarul tag

usage: update-release [options] [VERSION]

  VERSION        version to use, digits and dots: 0.1.2 (the git tag is v0.1.2;
                 default: the newest v*.*.* tag on GitHub)
  -v, --version  same as VERSION, as an option
  -n, --dry-run  print what would be written; do not change any file
  -h, --help     show this help

Run from the repository root. Through the flake, pass the flags after `--`:

  nix run .#update-release -- -h
  nix run .#update-release
  nix run .#update-release -- 0.1.2

The script only edits nix/release.nix. Review `git diff`, then commit and push.
USAGE
}

die() {
  echo "update-release: $*" >&2
  exit 1
}

version=""
dry_run=0
while [ $# -gt 0 ]; do
  case "$1" in
    -h | --help)
      usage
      exit 0
      ;;
    -n | --dry-run) dry_run=1 ;;
    -v | --version)
      [ $# -ge 2 ] || die "$1 needs a version, e.g. $1 0.1.2"
      version="$2"
      shift
      ;;
    -*) die "unknown option '$1' (try --help)" ;;
    *)
      [ -z "$version" ] || die "more than one version given"
      version="$1"
      ;;
  esac
  shift
done

[ -f flake.nix ] && [ -d nix ] || die "run this from the jarul repository root"

# The highest v<digits.digits.digits> tag, by version order.
latest_version() {
  local found
  found="$(curl -fsSL "https://api.github.com/repos/${repo}/tags?per_page=100" |
    sed -n 's/.*"name": *"v\([0-9][0-9]*\.[0-9][0-9]*\.[0-9][0-9]*\)".*/\1/p' |
    sort -V | tail -n 1)"
  [ -n "$found" ] || die "no v<major>.<minor>.<patch> tag found on github.com/${repo}; push a tag first"
  echo "$found"
}

[ -n "$version" ] || version="$(latest_version)"
[[ "$version" =~ $version_re ]] || die "'$version' is not a version like 0.1.2 (digits and dots only)"

tag="v${version}"
url="https://github.com/${repo}/archive/refs/tags/${tag}.tar.gz"

echo "fetching ${url}"
hash="$(nix store prefetch-file --unpack --json --hash-type sha256 "$url" 2>/dev/null |
  sed -n 's/.*"hash": *"\([^"]*\)".*/\1/p')" ||
  true
[ -n "$hash" ] || die "could not fetch ${url}: is the tag ${tag} pushed to GitHub?"

new_contents="$(
  cat <<NIX
{ lib }:

{
  version = "${version}";
  url = "${url}";
  hash = "${hash}";
}
NIX
)"

echo "version: ${version}"
echo "hash:    ${hash}"

if [ "$dry_run" -eq 1 ]; then
  echo "dry run: ${release_file} not changed"
  exit 0
fi

printf '%s\n' "$new_contents" >"$release_file"
echo "wrote ${release_file}"

if git rev-parse --git-dir >/dev/null 2>&1 && ! git diff --quiet -- "$release_file"; then
  git --no-pager diff -- "$release_file"
else
  echo "no change: ${release_file} was already up to date"
fi

echo "next: review the diff, then commit and push ${release_file}"
