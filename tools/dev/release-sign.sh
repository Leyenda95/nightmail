#!/usr/bin/env bash
# Signs a release's SHA256SUMS.txt with a key kept offline, and checks such a signature (step 1).
# An Ed25519 signature made with ssh-keygen: it comes with OpenSSH on Linux, macOS and Windows 10/11, so neither the
# signer nor whoever checks a download needs anything new.
#
#   bash tools/dev/release-sign.sh keygen <folder on the offline medium>
#       Once. Makes the key pair nightmail-release (private, protected by a passphrase: never on a computer that is
#       online, never in git or the cloud) and nightmail-release.pub, and prints the line for the signers file. Publish
#       that line in the repository (tools/dev/release-signers) AND in a second channel (e.g. a signed post or the
#       project page), so that whoever takes over the GitHub account cannot swap it unnoticed.
#   bash tools/dev/release-sign.sh sign <private key> <release folder>
#       On the offline computer, after release-sums.ps1: writes <release folder>/SHA256SUMS.txt.sig. Upload it next to
#       SHA256SUMS.txt.
#   bash tools/dev/release-sign.sh verify <signers file> <release folder>
#       What anyone can do with a download: checks the signature of SHA256SUMS.txt against the signers file, then every
#       file listed in it that is present (sha256sum -c --ignore-missing).
#
# Windows (PowerShell, same OpenSSH), to check by hand:
#   Get-Content SHA256SUMS.txt -Raw | ssh-keygen -Y verify -f release-signers -I nightmail-release -n nightmail-release -s SHA256SUMS.txt.sig
#   then compare (Get-FileHash <file>).Hash with its line in SHA256SUMS.txt.
#
# The namespace "nightmail-release" ties the signature to this use: a signature made with the same key for anything
# else (git commits, another file type) does not verify here.
set -euo pipefail

NAMESPACE=nightmail-release
IDENTITY=nightmail-release

usage() {
  sed -n '2,24p' "$0"
  exit 2
}

[ $# -ge 1 ] || usage
command -v ssh-keygen >/dev/null || { echo "ERROR: ssh-keygen (OpenSSH) is not installed."; exit 1; }

case "$1" in
  keygen)
    [ $# -eq 2 ] || usage
    dir="$2"
    mkdir -p "$dir"
    key="$dir/nightmail-release"
    [ ! -e "$key" ] || { echo "ERROR: $key already exists: never replace a published key by accident."; exit 1; }
    # -a 200: many KDF rounds for the passphrase that protects the private key at rest.
    ssh-keygen -t ed25519 -a 200 -C "$IDENTITY" -f "$key"
    echo
    echo "Line for tools/dev/release-signers (and for the second channel):"
    echo "$IDENTITY namespaces=\"$NAMESPACE\" $(cut -d' ' -f1,2 "$key.pub")"
    ;;
  sign)
    [ $# -eq 3 ] || usage
    key="$2"
    sums="$3/SHA256SUMS.txt"
    [ -f "$sums" ] || { echo "ERROR: no $sums (run release-sums.ps1 first)."; exit 1; }
    rm -f "$sums.sig"
    ssh-keygen -Y sign -f "$key" -n "$NAMESPACE" "$sums"
    echo "Signed: $sums.sig"
    ;;
  verify)
    [ $# -eq 3 ] || usage
    signers="$2"
    dir="$3"
    sums="$dir/SHA256SUMS.txt"
    [ -f "$sums" ] && [ -f "$sums.sig" ] || { echo "ERROR: $dir needs SHA256SUMS.txt and SHA256SUMS.txt.sig."; exit 1; }
    ssh-keygen -Y verify -f "$signers" -I "$IDENTITY" -n "$NAMESPACE" -s "$sums.sig" < "$sums"
    (cd "$dir" && sha256sum -c --ignore-missing --strict SHA256SUMS.txt)
    ;;
  *)
    usage
    ;;
esac
