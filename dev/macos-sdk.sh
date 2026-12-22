#!/bin/sh
# Makes a stub of the macOS SDK, enough for rust-lld to link terkit for
# aarch64-apple-darwin on Linux. CI builds the macOS binary this way,
# because GitHub's macOS runners are too unreliable to build releases on.
#
# Usage: dev/macos-sdk.sh <dir>
#
# Then build with
#
#   rustup target add aarch64-apple-darwin
#   SDKROOT=<dir> CARGO_TARGET_AARCH64_APPLE_DARWIN_LINKER=rust-lld \
#       cargo build --target aarch64-apple-darwin
#
# The dist profile also needs LLVM's dsymutil on PATH, which rustc runs
# to make terkit.dSYM.
#
# Apple's SDK may only be used on Apple hardware, so this one has no
# headers or libraries, only text-based stubs (.tbd files). Each tells
# the linker a library's install name and the symbols it exports:
#
# - libSystem's comes from Zig, which generates it from Apple's SDK. The
#   script downloads the source of a Zig release from one of Zig's
#   community mirrors, checks its hash, and takes the stub out of it.
#   The stub's targets name arm64e, not arm64, which lld accepts as the
#   same CPU.
# - The others are written here. The libc crate links libiconv but uses
#   none of its symbols. notify's FSEvents watcher calls CoreFoundation
#   and CoreServices, so their stubs list every symbol that it can use,
#   both to watch a path and to stop watching one, and not only the
#   ones that terkit's code reaches now. If the link fails because one
#   is undefined, a newer notify uses something else: add it to the
#   stub of the framework that exports it (CF* to CoreFoundation,
#   FSEvent* to CoreServices).

set -eu

if [ $# -ne 1 ]; then
    echo "usage: $0 <dir>" >&2
    exit 2
fi
out=$1

# The source of the Zig release, and its SHA-256 from
# https://ziglang.org/download/index.json.
zig="zig-0.17.1"
zig_sha256=1e89bf06610b769a8c77676c6c8d54b093a0db60f4891f2f91014829012f0e24

# Zig asks automated downloads to use its community mirrors instead of
# ziglang.org. These are the ones that
# https://ziglang.org/download/community-mirrors.txt listed and that
# answered in December 2026. We try them in random order, so that no
# mirror gets all of our downloads, until one gives us the right file.
mirrors=$(shuf <<'EOF'
https://pkg.hexops.org/zig
https://zig.linus.dev/zig
https://zig.squirl.dev
https://zig.mirror.mschae23.de/zig
https://ziglang.freetls.fastly.net
https://zig.tilok.dev
https://zig-mirror.tsimnet.eu/zig
https://pkg.earth/zig
https://fs.liujiacai.net/zigbuilds
https://zigmirror.com
https://zig.chainsafe.dev
https://zig.savalione.com
https://zig.bcr.ist
https://zig.vortan.dev/zig
https://pkg.alexrp.com/zig
EOF
)

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
tarball=$work/$zig.tar.xz
for mirror in $mirrors; do
    # Give up on a mirror that doesn't answer or sends too slowly.
    if curl -fsSL --connect-timeout 10 --speed-limit 100000 --speed-time 15 \
        -o "$tarball" "$mirror/$zig.tar.xz" &&
        echo "$zig_sha256  $tarball" | sha256sum -c --status; then
        echo "got $zig.tar.xz from $mirror" >&2
        break
    fi
    echo "$0: couldn't get $zig.tar.xz from $mirror" >&2
    rm -f "$tarball"
done
if [ ! -f "$tarball" ]; then
    echo "$0: no mirror had $zig.tar.xz" >&2
    exit 1
fi

rm -rf "$out"
mkdir -p "$out/usr/lib" "$out/System/Library/Frameworks"
tar -xJOf "$tarball" "$zig/lib/libc/darwin/libSystem.tbd" > "$out/usr/lib/libSystem.tbd"
# rustc links libc and libm too, which are other names of libSystem.
for name in c m; do
    ln -s libSystem.tbd "$out/usr/lib/lib$name.tbd"
done

# Writes a stub. The arguments are its path in the SDK, the library's
# install name, its compatibility version, and its symbols. The
# compatibility version is the real library's, and a program records it
# as the oldest version of the library that it can use.
stub() {
    path=$1 install_name=$2 compatibility=$3
    shift 3
    mkdir -p "$(dirname "$out/$path")"
    {
        echo "--- !tapi-tbd"
        echo "tbd-version: 4"
        echo "targets: [ arm64-macos, x86_64-macos ]"
        echo "install-name: '$install_name'"
        echo "compatibility-version: $compatibility"
        if [ $# -gt 0 ]; then
            echo "exports:"
            echo "  - targets: [ arm64-macos, x86_64-macos ]"
            echo "    symbols: [ $(printf '_%s, ' "$@" | sed 's/, $//') ]"
        fi
        echo "..."
    } > "$out/$path"
}

stub usr/lib/libiconv.tbd /usr/lib/libiconv.2.dylib 7

stub System/Library/Frameworks/CoreFoundation.framework/CoreFoundation.tbd \
    /System/Library/Frameworks/CoreFoundation.framework/Versions/A/CoreFoundation \
    150 \
    CFArrayAppendValue \
    CFArrayCreateMutable \
    CFArrayGetCount \
    CFArrayGetValueAtIndex \
    CFArrayInsertValueAtIndex \
    CFArrayRemoveValueAtIndex \
    CFRelease \
    CFRetain \
    CFRunLoopGetCurrent \
    CFRunLoopIsWaiting \
    CFRunLoopRun \
    CFRunLoopStop \
    CFStringCompare \
    CFURLCopyAbsoluteURL \
    CFURLCopyFileSystemPath \
    CFURLCopyLastPathComponent \
    CFURLCreateCopyAppendingPathComponent \
    CFURLCreateCopyDeletingLastPathComponent \
    CFURLCreateFilePathURL \
    CFURLCreateFileReferenceURL \
    CFURLCreateFromFileSystemRepresentation \
    CFURLResourceIsReachable \
    kCFAllocatorDefault \
    kCFRunLoopDefaultMode \
    kCFTypeArrayCallBacks

# The FSEvents functions are in a framework inside CoreServices, which
# re-exports them.
stub System/Library/Frameworks/CoreServices.framework/CoreServices.tbd \
    /System/Library/Frameworks/CoreServices.framework/Versions/A/CoreServices \
    1 \
    FSEventStreamCreate \
    FSEventStreamGetDeviceBeingWatched \
    FSEventStreamInvalidate \
    FSEventStreamRelease \
    FSEventStreamScheduleWithRunLoop \
    FSEventStreamStart \
    FSEventStreamStop \
    FSEventsGetCurrentEventId \
    FSEventsPurgeEventsForDeviceUpToEventId
