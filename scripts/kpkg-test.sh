#!/bin/sh
# Host test for the shell-script package manager (kports/kpkg/kpkg).
# Builds a tiny fixture package from source with a temp repo/prefix/cache,
# then exercises list/info/build/install/query/remove.  No network needed.
set -eu

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
KPKG="$ROOT/kports/kpkg/kpkg"
TMP=$(mktemp -d "${TMPDIR:-/tmp}/zold-kpkg-test.XXXXXX")
trap 'rm -rf "$TMP"' 0

export KPKG_REPO="$TMP/repo"
export KPKG_CACHE="$TMP/cache"
export KPKG_WORK="$TMP/work"
export KPKG_PREFIX="$TMP/prefix"
export KPKG_SHELL=sh

mkdir -p "$KPKG_REPO/hello/src" "$KPKG_PREFIX"

cat > "$KPKG_REPO/hello/recipe.sh" <<'EOF'
pkgname=hello-fixture
pkgver=1.0
pkgdesc="Fixture package built from a local source tree"
arch=x86_64
source=
depends=
EOF

cat > "$KPKG_REPO/hello/build.sh" <<'EOF'
#!/bin/sh
cp "$srcdir/message.txt" "$builddir/message.txt"
EOF

cat > "$KPKG_REPO/hello/package.sh" <<'EOF'
#!/bin/sh
mkdir -p "$pkgdir/usr/share/hello"
cp "$builddir/message.txt" "$pkgdir/usr/share/hello/message.txt"
EOF

printf 'hello-from-source\n' > "$KPKG_REPO/hello/src/message.txt"
chmod +x "$KPKG_REPO/hello/build.sh" "$KPKG_REPO/hello/package.sh"

# list / info
out=$(sh "$KPKG" list)
case "$out" in
    *hello*) : ;;
    *) echo "kpkg-test: list did not contain fixture: $out" >&2; exit 1 ;;
esac

out=$(sh "$KPKG" info hello)
printf '%s\n' "$out" | grep -q 'name: hello-fixture'
printf '%s\n' "$out" | grep -q 'version: 1.0'

# build
sh "$KPKG" build hello
test -f "$KPKG_WORK/hello-fixture-1.0/package/usr/share/hello/message.txt"
grep -q 'hello-from-source' "$KPKG_WORK/hello-fixture-1.0/package/usr/share/hello/message.txt"

# install + query
sh "$KPKG" install hello
test -f "$KPKG_PREFIX/usr/share/hello/message.txt"
test -f "$KPKG_PREFIX/var/lib/kpkg/hello-fixture.files"
grep -q 'usr/share/hello/message.txt' "$KPKG_PREFIX/var/lib/kpkg/hello-fixture.files"
sh "$KPKG" query hello-fixture >/dev/null

# remove + query must now fail
sh "$KPKG" remove hello-fixture
test ! -e "$KPKG_PREFIX/usr/share/hello/message.txt"
if sh "$KPKG" query hello-fixture >/dev/null 2>&1; then
    echo "kpkg-test: query still succeeds after remove" >&2
    exit 1
fi

# unknown commands fail
if sh "$KPKG" frobnicate >/dev/null 2>&1; then
    echo "kpkg-test: unknown command unexpectedly succeeded" >&2
    exit 1
fi

# the real repository recipes are readable and rust-minimal names its base
KPKG_REPO="$ROOT/kports" sh "$KPKG" info rust-minimal | grep -q 'rustc_codegen_gcc'
KPKG_REPO="$ROOT/kports" sh "$KPKG" list | grep -qx 'kpkg'
KPKG_REPO="$ROOT/kports" sh "$KPKG" list | grep -qx 'kinit-rc'

# every package named in PACKAGES.md exists as a recipe in the real repo
for requested in $(grep '^- ' "$ROOT/kports/PACKAGES.md" | sed 's/^- //'); do
    if [ ! -f "$ROOT/kports/$requested/recipe.sh" ]; then
        echo "kpkg-test: missing recipe for requested package: $requested" >&2
        exit 1
    fi
done

# Packages that gained native implementations must build from the real crate,
# not from the fail-loudly scaffold stub, and the binaries they name must exist.
for pkg in zold-system-procs zold-system-tty zold-ultils-system zold-shadow zold-user-permision; do
    if grep -q 'not ported yet' "$ROOT/kports/$pkg/build.sh"; then
        echo "kpkg-test: $pkg is still a scaffold stub" >&2
        exit 1
    fi
    grep -q '^source=\.\./\.\./user$' "$ROOT/kports/$pkg/recipe.sh" || {
        echo "kpkg-test: $pkg does not build from the user crate" >&2
        exit 1
    }
    test -x "$ROOT/kports/$pkg/build.sh" || {
        echo "kpkg-test: $pkg build.sh is not executable" >&2
        exit 1
    }
    test -f "$ROOT/kports/$pkg/package.sh" || {
        echo "kpkg-test: $pkg has no package.sh" >&2
        exit 1
    }
done
for prog in login ps stty df uptime id chmod chown; do
    test -f "$ROOT/user/src/bin/$prog.rs" || {
        echo "kpkg-test: missing native source for $prog" >&2
        exit 1
    }
done

# kpkg-deps resolves the real repository graph (dependencies first, deduped)
deps_out=$(KPKG_REPO="$ROOT/kports" sh "$ROOT/kports/kpkg-deps/kpkg-deps" vim kinit)
expected_deps="klibc
vim
kinit"
if [ "$deps_out" != "$expected_deps" ]; then
    echo "kpkg-test: unexpected kpkg-deps order: $deps_out" >&2
    exit 1
fi
if KPKG_REPO="$ROOT/kports" sh "$ROOT/kports/kpkg-deps/kpkg-deps" no-such-pkg >/dev/null 2>&1; then
    echo "kpkg-test: kpkg-deps accepted an unknown package" >&2
    exit 1
fi

echo "kpkg-test: PASS"
