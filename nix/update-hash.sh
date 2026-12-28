#!/usr/bin/env bash
# `nix run .#update -- hash [version]`
#
# Refresh nix/release.nix from a published jarul GitHub release, so the
# `jarul-bin` package has a matching hash for remote users of the flake.
#
# It downloads the release .deb, computes its SRI hash, and rewrites
# nix/release.nix. It does not commit, push, tag or open a pull request: review
# the diff, then commit and push.
#
set -euo pipefail

repo="y-jar/jarul"
release_file="nix/release.nix"
# jarul uses plain semantic versions: digits and dots, three parts (0.1.2).
version_re='^[0-9]+\.[0-9]+\.[0-9]+$'

usage() {
  cat <<'USAGE'
update hash: refresh nix/release.nix from a published jarul release

usage: update hash [options] [VERSION]

  VERSION        version to use, digits and dots: 0.1.2 (the git tag is v0.1.2;
                 default: the latest published release)
  -v, --version  same as VERSION, as an option
  -n, --dry-run  print what would be written; do not change anything
  -h, --help     show this help

Run it once the release draft is published: a draft has no public download URL.
Then review `git diff` and commit and push nix/release.nix.
USAGE
}

die() {
  echo "update hash: $*" >&2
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

# The newest published (non-draft) release, including prereleases.
latest_version() {
  local found
  found="$(curl -fsSL "https://api.github.com/repos/${repo}/releases?per_page=100" |
    sed -n 's/.*"tag_name": *"v\([0-9][0-9]*\.[0-9][0-9]*\.[0-9][0-9]*\)".*/\1/p' |
    sort -V | tail -n 1)"
  [ -n "$found" ] || die "could not find a published release (is the draft published?)"
  echo "$found"
}

[ -n "$version" ] || version="$(latest_version)"
[[ "$version" =~ $version_re ]] || die "'$version' is not a version like 0.1.2 (digits and dots only)"

tag="v${version}"
url="https://github.com/${repo}/releases/download/${tag}/jarul-${version}-amd64.deb"

tmp="$(mktemp)"
trap 'rm -f "$tmp"' EXIT

echo "downloading ${url}"
curl -fsSL --retry 3 -o "$tmp" "$url" ||
  die "download failed: is ${tag} published (not a draft) with jarul-${version}-amd64.deb attached?"

hash="$(nix hash file --type sha256 --sri "$tmp")"

new_contents="$(
  cat <<NIX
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

echo
echo "Next: git commit -am \"nix: release hash ${tag}\" && git push origin main"
