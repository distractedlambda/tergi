#!/bin/sh
# Makes a stub of the macOS SDK, enough for rust-lld to link tergi for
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
# to make tergi.dSYM.
#
# Apple's SDK may only be used on Apple hardware, so this one has no
# headers or libraries, only text-based stubs (.tbd files). Each tells
# the linker a library's install name and the symbols it exports:
#
# - libSystem's comes from Zig, which generates it from Apple's SDK. The
#   script downloads it from Zig's repository on GitHub and checks its
#   hash. That repository stops at Zig 0.15.2, when Zig moved to
#   Codeberg. Its stub comes from the macOS 15.5 SDK, which is new
#   enough: tergi runs on macOS 11 and later, so it can't need newer
#   symbols.
# - The others are written here. The libc crate links libiconv but uses
#   none of its symbols. notify's FSEvents watcher calls CoreFoundation
#   and CoreServices, so their stubs list the symbols that it uses. If
#   the link fails because one is undefined, a newer notify uses
#   something else: add it to the stub of the framework that exports it
#   (CF* to CoreFoundation, FSEvent* to CoreServices).

set -eu

if [ $# -ne 1 ]; then
    echo "usage: $0 <dir>" >&2
    exit 2
fi
out=$1

# The commit of Zig 0.15.2.
zig_commit=e4cbd752c8c05f131051f8c873cff7823177d7d3
libsystem_sha256=4f96f1402e1950b1764ac6accd0d2b9c1ca197b7783caae5e838fd0a4b474028

rm -rf "$out"
mkdir -p "$out/usr/lib" "$out/System/Library/Frameworks"
curl -fsSL --retry 5 -o "$out/usr/lib/libSystem.tbd" \
    "https://raw.githubusercontent.com/ziglang/zig/$zig_commit/lib/libc/darwin/libSystem.tbd"
echo "$libsystem_sha256  $out/usr/lib/libSystem.tbd" | sha256sum -c --quiet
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
    CFRelease \
    CFRetain \
    CFRunLoopGetCurrent \
    CFRunLoopIsWaiting \
    CFRunLoopRun \
    CFRunLoopStop \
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
