#!/usr/bin/env bash
# Print the notices for the shared libraries bundled in an extracted AppImage:
# one section per build-host package that owns any of them, with the package's
# copyright file and the source package that builds it.
#
# linuxdeploy copies these libraries from the build host, so only that host's
# dpkg database can say where they came from. Fails if a library has no owning
# package or a package has no copyright file.
set -euo pipefail

if [ $# -ne 1 ] || [ ! -d "$1/usr/lib" ]; then
  echo "usage: $0 <squashfs-root>" >&2
  exit 1
fi
lib=${1%/}/usr/lib

multiarch=$(uname -m)-linux-gnu
declare -A libs_of
failed=0

# usr/lib/FrameForge holds the app's own resources, which the crate notices
# already cover.
while IFS= read -r -d '' so; do
  rel=${so#"$lib"/}
  # linuxdeploy copies libraries out of the host's library directories and
  # their plugin subdirectories, sometimes flattening them into usr/lib, so the
  # bundled path only matches the end of the host path. Copies elsewhere, such
  # as private ones under /opt or another architecture's, are not the source.
  # dpkg-query prints "pkg[:arch][, pkg...]: /path" per match, and its
  # diversion lines name no owner.
  owners=$(dpkg-query -S "*/$rel" 2> /dev/null | grep -v '^diversion ' |
    awk -F': ' -v ma="/$multiarch/" \
      '$2 ~ /^(\/usr)?\/lib\// && ($2 !~ /-linux-gnu/ || index($2, ma)) { print $1 }' |
    tr -s ', ' '\n' | sort -u) || true
  if [ -z "$owners" ]; then
    echo "no installed package owns $rel" >&2
    failed=1
    continue
  fi
  for pkg in $owners; do
    libs_of[$pkg]+=" $rel"
  done
done < <(find "$lib" -path "$lib/FrameForge" -prune -o \
  \( -type f -o -type l \) -name '*.so*' -print0 | sort -z)

# shellcheck source=/dev/null
distro=$(. /etc/os-release && echo "$PRETTY_NAME")
cat << EOF
Shared libraries bundled in the AppImage
========================================

The AppImage carries the shared libraries below, copied from the $distro build
host. Each package that provided any of them is listed with its copyright file.
The corresponding source of every package is its named source package at the
named version, available from the $distro archive, for example with
\`apt-get source <source package>=<version>\`.

EOF

for pkg in $(printf '%s\n' "${!libs_of[@]}" | sort); do
  copyright=/usr/share/doc/${pkg%%:*}/copyright
  if [ ! -s "$copyright" ]; then
    echo "$pkg has no copyright file at $copyright" >&2
    failed=1
    continue
  fi
  source=$(dpkg-query -W -f='${source:Package} ${source:Version}' "$pkg")
  printf -- '----------------------------------------------------------------------\n'
  printf 'Package: %s\nSource package: %s\nBundled:%s\n\n' "$pkg" "$source" "${libs_of[$pkg]}"
  cat "$copyright"
  echo
done

exit "$failed"
