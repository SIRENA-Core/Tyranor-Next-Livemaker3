#!/usr/bin/env bash
set -euo pipefail
umask 077

android_dir=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)
runtime_dir=$(dirname -- "$android_dir")
build="$runtime_dir/build"
source="$android_dir/src/main"
min_api=26
target_api=34
version_name=${LIVEMAKER_VERSION_NAME:-0.8.9}
version_code=${LIVEMAKER_VERSION_CODE:-20}
compile_only=false
release=false

case "${1:-}" in
    "") ;;
    --compile-only) compile_only=true ;;
    --release) release=true ;;
    *) printf 'Usage: %s [--compile-only|--release]\n' "$0" >&2; exit 2 ;;
esac
if (( $# > 1 )); then
    printf 'Usage: %s [--compile-only|--release]\n' "$0" >&2
    exit 2
fi

fail() {
    printf '%s\n' "$1" >&2
    exit 1
}

# Resolve symlinks and relative paths without GNU realpath -m, which macOS
# lacks. Missing trailing components are kept as-is.
resolve_path() {
    local path=$1 parent name
    case "$path" in
        /*) ;;
        *) path=$PWD/$path ;;
    esac
    if [[ -d "$path" ]]; then
        (cd -- "$path" && pwd -P)
        return 0
    fi
    parent=$(dirname -- "$path")
    name=$(basename -- "$path")
    if [[ -d "$parent" ]]; then
        printf '%s/%s\n' "$(cd -- "$parent" && pwd -P)" "$name"
    else
        printf '%s/%s\n' "$(resolve_path "$parent")" "$name"
    fi
}

sdk=${ANDROID_SDK_ROOT:-${ANDROID_HOME:-}}
[[ -n "$sdk" ]] || fail 'Set ANDROID_SDK_ROOT or ANDROID_HOME to an installed Android SDK.'
sdk=$(resolve_path "$sdk")
android_jar="$sdk/platforms/android-${LIVEMAKER_COMPILE_API:-36}/android.jar"
tools="$sdk/build-tools/${LIVEMAKER_BUILD_TOOLS:-36.0.0}"
jdk=${JAVA_HOME:-}
if [[ -z "$jdk" ]]; then
    if [[ "$(uname -s)" == Darwin && -x /usr/libexec/java_home ]]; then
        jdk=$(/usr/libexec/java_home 2>/dev/null) || jdk=
    fi
fi
if [[ -z "$jdk" ]]; then
    javac_path=$(command -v javac) || fail 'Set JAVA_HOME or put the JDK on PATH.'
    javac_path=$(resolve_path "$javac_path")
    jdk=$(dirname -- "$(dirname -- "$javac_path")")
fi
jdk=$(resolve_path "$jdk")
[[ -f "$android_jar" ]] || fail "Android platform not found: $android_jar"
for executable in "$tools/aapt2" "$tools/zipalign" "$jdk/bin/javac" "$jdk/bin/java" \
        "$jdk/bin/jar" "$jdk/bin/keytool"; do
    [[ -x "$executable" ]] || fail "Required tool not found: $executable"
done
for tool_jar in "$tools/lib/d8.jar" "$tools/lib/apksigner.jar"; do
    [[ -f "$tool_jar" ]] || fail "Required tool not found: $tool_jar"
done

if [[ "$release" == true ]]; then
    keystore=$(resolve_path "${LIVEMAKER_KEYSTORE:?Provide a distribution keystore}")
    passfile=$(resolve_path "${LIVEMAKER_KEYSTORE_PASSWORD_FILE:?Provide its password file}")
    alias_name=${LIVEMAKER_KEY_ALIAS:-livemaker}
    [[ -r "$keystore" && -r "$passfile" ]] || fail 'Distribution signing files are unreadable.'
fi

libs=$(resolve_path "${LIVEMAKER_JNI_LIBS:-$build/jniLibs}")
mkdir -p -- "$build"
work=$(mktemp -d "$build/apk.XXXXXXXX")
trap 'rm -rf -- "$work"' EXIT
mkdir -p -- "$work/generated" "$work/classes" "$work/dex" "$work/tmp"
export TMPDIR="$work/tmp" TMP="$work/tmp" TEMP="$work/tmp"
export JAVA_TOOL_OPTIONS="-XX:-UsePerfData -Djava.io.tmpdir=\"$TMPDIR\" -Duser.home=\"$work\""
export PYTHONDONTWRITEBYTECODE=1
cd -- "$work"

"$tools/aapt2" compile --dir "$source/res" -o resources.zip
"$tools/aapt2" link -I "$android_jar" --manifest "$source/AndroidManifest.xml" \
    --java generated --min-sdk-version "$min_api" --target-sdk-version "$target_api" \
    --version-code "$version_code" --version-name "$version_name" -o unsigned.apk resources.zip

# macOS ships bash 3.2, which has no mapfile.
java_files=()
while IFS= read -r java_file; do
    java_files+=("$java_file")
done < <(find "$source/java" generated -name '*.java' -type f | sort)
(( ${#java_files[@]} > 0 )) || fail 'No Java sources found.'
"$jdk/bin/javac" -encoding UTF-8 -source 8 -target 8 -Xlint:-options \
    -bootclasspath "$android_jar" -classpath "$tools/core-lambda-stubs.jar" \
    -d classes "${java_files[@]}"
"$jdk/bin/jar" --create --file classes.jar -C classes .
"$jdk/bin/java" -cp "$tools/lib/d8.jar" com.android.tools.r8.D8 \
    --min-api "$min_api" --lib "$android_jar" --output dex classes.jar

if [[ "$compile_only" == true ]]; then
    printf 'Compiled LiveMaker Android resources and Java for API %s+\n' "$min_api"
    exit 0
fi

python3 - "$libs" <<'PYTHON'
from pathlib import Path
import struct
import sys
import zipfile

root = Path(sys.argv[1])
libraries = []
for abi, machine in (("arm64-v8a", 183), ("x86_64", 62)):
    library = root / abi / "liblivemaker_android.so"
    if not library.is_file():
        continue
    with library.open("rb") as stream:
        header = stream.read(20)
    if (len(header) != 20 or header[:6] != b"\x7fELF\x02\x01"
            or struct.unpack_from("<HH", header, 16) != (3, machine)):
        sys.exit(f"Invalid shared library for {abi}: {library}")
    libraries.append((abi, library))
if not libraries:
    sys.exit(f"No LiveMaker native libraries found in {root}")

with zipfile.ZipFile("unsigned.apk", "a") as archive:
    for dex in sorted(Path("dex").glob("classes*.dex")):
        archive.write(dex, dex.name, compress_type=zipfile.ZIP_DEFLATED)
    for abi, library in libraries:
        archive.write(library, f"lib/{abi}/{library.name}", compress_type=zipfile.ZIP_STORED)
PYTHON

if [[ "$release" == true ]]; then
    password="file:$passfile"
else
    keystore="$build/debug.keystore"
    alias_name=androiddebugkey
    password=pass:android
    if [[ ! -f "$keystore" ]]; then
        "$jdk/bin/keytool" -genkeypair -keystore debug.keystore \
            -storepass android -keypass android -alias androiddebugkey \
            -dname 'CN=Android Debug,O=LiveMaker Runtime,C=US' \
            -keyalg RSA -keysize 2048 -validity 10000
        ln -f debug.keystore "$keystore" 2>/dev/null || [[ -f "$keystore" ]]
    fi
fi

"$tools/zipalign" -P 16 -f 4 unsigned.apk aligned.apk
"$jdk/bin/java" -jar "$tools/lib/apksigner.jar" sign \
    --ks "$keystore" --ks-key-alias "$alias_name" --ks-pass "$password" \
    --out LiveMakerRuntime.apk aligned.apk
"$jdk/bin/java" -jar "$tools/lib/apksigner.jar" verify LiveMakerRuntime.apk
"$tools/zipalign" -c -P 16 4 LiveMakerRuntime.apk
if [[ "$release" == true ]]; then
    output="$build/release/LiveMakerRuntime-${version_name}.apk"
    mkdir -p -- "$(dirname "$output")"
else
    output="$build/LiveMakerRuntime.apk"
fi
mv -f -- LiveMakerRuntime.apk "$output"
printf '%s\n' "$output"
