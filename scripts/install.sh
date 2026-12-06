#!/bin/sh
# Build the release artifacts with Cargo and install them.
#
# The workspace is pure Rust, so the whole install surface is one private
# executable, one generated D-Bus service file, and three portal metadata
# files. This script replaces the former Meson packaging layer; run it
# directly or from a distribution package recipe.
#
# Usage:
#   ./scripts/install.sh [--prefix PREFIX] [--libexecdir DIR] [--datadir DIR]
#                        [--no-build]
#
#   --prefix PREFIX   Installation prefix (default /usr)
#   --libexecdir DIR  Directory for private executables, under the prefix or
#                     absolute (default libexec)
#   --datadir DIR     Architecture-independent data directory, under the
#                     prefix or absolute (default share)
#   --no-build        Skip the cargo build and install from target/release
#                     as-is (the build must already exist)
#
# Honors DESTDIR for staged distribution packaging; the generated D-Bus
# Exec path records the final (staged) path, without DESTDIR:
#
#   DESTDIR="$PWD/stage" ./scripts/install.sh --prefix /usr
set -eu

usage() {
    # Everything from the first prose line up to `set -eu`, so editing the
    # header cannot silently truncate `--help`.
    sed -n '2,/^set -eu$/p' "$0" | sed '$d; s/^# \{0,1\}//'
    exit "${1:-0}"
}

prefix=/usr
libexecdir=libexec
datadir=share
build=yes

while [ $# -gt 0 ]; do
    case $1 in
        --prefix=*) prefix=${1#*=}; shift ;;
        --libexecdir=*) libexecdir=${1#*=}; shift ;;
        --datadir=*) datadir=${1#*=}; shift ;;
        --prefix) prefix=${2:?}; shift 2 ;;
        --libexecdir) libexecdir=${2:?}; shift 2 ;;
        --datadir) datadir=${2:?}; shift 2 ;;
        --no-build) build=no; shift ;;
        --help|-h) usage 0 ;;
        *) printf 'unknown option: %s\n' "$1" >&2; usage 1 ;;
    esac
done

repo=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
case $libexecdir in /*) libexec=$libexecdir ;; *) libexec=$prefix/$libexecdir ;; esac
case $datadir in /*) data=$datadir ;; *) data=$prefix/$datadir ;; esac

if [ "$build" = yes ]; then
    cargo build \
        --manifest-path "$repo/Cargo.toml" \
        --locked --release \
        -p xdg-desktop-portal-atrium
fi
# Honor the target directory Cargo actually used. `--no-build` packaging must
# not silently install a host artifact where a cross build was expected.
target=${CARGO_TARGET_DIR:-$repo/target}/release
if [ ! -x "$target/xdg-desktop-portal-atrium" ]; then
    printf 'error: %s is missing; run the build first or drop --no-build\n' \
        "$target/xdg-desktop-portal-atrium" >&2
    exit 1
fi

stage=${DESTDIR:-}
install -Dm755 "$target/xdg-desktop-portal-atrium" \
    "$stage$libexec/xdg-desktop-portal-atrium"

# The D-Bus activation Exec path is resolved through the *final* prefix,
# never through DESTDIR, or the session bus would try to launch the file
# inside the staging tree.
service=$stage$data/dbus-1/services/org.freedesktop.impl.portal.desktop.atrium.service
service_tmp=$(mktemp)
trap 'rm -f "$service_tmp"' EXIT
# `|` is the sed delimiter, so it must not occur in a substituted value.
case $libexec in
    *'|'*) printf 'error: --libexecdir must not contain "|"\n' >&2; exit 1 ;;
esac
sed "s|@libexecdir@|$libexec|" \
    "$repo/contrib/dbus-1/services/org.freedesktop.impl.portal.desktop.atrium.service.in" \
    > "$service_tmp"
# A placeholder that survives into the installed file is only discovered when
# the session bus fails to activate the backend, so refuse to install one.
if grep -q '@[a-zA-Z_][a-zA-Z0-9_]*@' "$service_tmp"; then
    printf 'error: unsubstituted placeholder left in the D-Bus service file:\n' >&2
    grep -o '@[a-zA-Z_][a-zA-Z0-9_]*@' "$service_tmp" | sort -u | sed 's/^/  /' >&2
    exit 1
fi
install -Dm644 "$service_tmp" "$service"

install -Dm644 "$repo/contrib/xdg-desktop-portal/portals/atrium.portal" \
    "$stage$data/xdg-desktop-portal/portals/atrium.portal"
install -Dm644 "$repo/contrib/xdg-desktop-portal/tessera-portals.conf" \
    "$stage$data/xdg-desktop-portal/tessera-portals.conf"
install -Dm644 "$repo/contrib/xdg-desktop-portal/atrium-portals.conf" \
    "$stage$data/xdg-desktop-portal/atrium-portals.conf"
# The MIT license text ships with the package: most distributions reject a
# package whose license is not installed alongside it.
install -Dm644 "$repo/LICENSE" \
    "$stage$data/doc/xdg-desktop-portal-atrium/LICENSE"

# `install -D` creates missing directories with the build host's umask, so a
# packaging build under `umask 077` would ship 0700 system directories. Set the
# modes the package is expected to have, independent of the caller's umask.
[ -z "$stage" ] || chmod 0755 "$stage$libexec" "$stage$data" \
    "$stage$data/dbus-1" "$stage$data/dbus-1/services" \
    "$stage$data/xdg-desktop-portal" "$stage$data/xdg-desktop-portal/portals" \
    "$stage$data/doc" "$stage$data/doc/xdg-desktop-portal-atrium"

printf 'installed:\n'
printf '  %s\n' \
    "$libexec/xdg-desktop-portal-atrium" \
    "$data/dbus-1/services/org.freedesktop.impl.portal.desktop.atrium.service" \
    "$data/xdg-desktop-portal/portals/atrium.portal" \
    "$data/xdg-desktop-portal/tessera-portals.conf" \
    "$data/xdg-desktop-portal/atrium-portals.conf" \
    "$data/doc/xdg-desktop-portal-atrium/LICENSE"
[ -z "$stage" ] || printf 'staged under %s\n' "$stage"
