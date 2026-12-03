#!/usr/bin/env bash
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
cd "$root"
usage() { echo '用法：bash scripts/package-macos.sh [arm64|x86_64] [--no-zip]'; }
architecture=''
no_zip=false
for arg in "$@"; do
  case "$arg" in
    --no-zip) no_zip=true ;;
    -h|--help) usage; exit 0 ;;
    arm64|aarch64|x86_64)
      [[ -z "$architecture" ]] || { usage >&2; exit 2; }
      architecture="$arg" ;;
    *) usage >&2; exit 2 ;;
  esac
done
[[ "$(uname -s)" == Darwin ]] || { echo '请在 macOS 执行打包（需要 Xcode Command Line Tools）' >&2; exit 1; }
version=1.27.0
case "${architecture:-$(uname -m)}" in
  arm64|aarch64) arch=arm64; target=aarch64-apple-darwin; asset=603209747; hash=dd21e79e566314394214906d3338c505d337af536fc580c022ee3fadffad0c97 ;;
  x86_64) arch=x86_64; target=x86_64-apple-darwin; asset=603209765; hash=8aca3c77a1b16b9a3d6b8a380e5e38a0e6abf6d241bb32dcf3cf8b67abbff5d8 ;;
  *) echo '架构只能为 arm64 或 x86_64' >&2; exit 1 ;;
esac

stage_start() { stage="$1"; started=$SECONDS; printf '\n▶ %s\n' "$stage"; }
stage_done() { printf '  %s：%d 秒\n' "$stage" "$((SECONDS - started))"; }
total_start=$SECONDS
stage_start '准备并校验 Deskflow 引擎'
cache="$root/target/package-cache"
mkdir -p "$cache" "$root/dist"
scratch="$(mktemp -d "$cache/macos.XXXXXXXX")"
mount="$scratch/mount"
filename="deskflow-$version-macos-$arch.dmg"
archive="${ERYFLOW_ENGINE_DMG:-$cache/$filename}"
if [[ ! -f "$archive" ]]; then
  curl --fail --location --retry 2 --connect-timeout 15 -o "$scratch/$filename" "https://github.com/deskflow/deskflow/releases/download/v$version/$filename" ||
    curl --fail --location --retry 2 --connect-timeout 15 -H 'Accept: application/octet-stream' -o "$scratch/$filename" "https://api.github.com/repos/deskflow/deskflow/releases/assets/$asset"
  printf '%s  %s\n' "$hash" "$scratch/$filename" | shasum -a 256 -c -
  mv "$scratch/$filename" "$archive"
else
  echo "使用已有引擎：$archive"
  printf '%s  %s\n' "$hash" "$archive" | shasum -a 256 -c -
fi
stage_done
stage_start '挂载并复制引擎'
hdiutil attach -readonly -nobrowse -mountpoint "$mount" "$archive" >/dev/null
trap 'hdiutil detach "$mount" >/dev/null || true' EXIT
input_app="$(find "$mount" -maxdepth 2 -type d -iname 'deskflow.app' -print -quit)"
[[ -n "$input_app" && -x "$input_app/Contents/MacOS/deskflow-core" ]] || { echo '发布包缺少 deskflow-core' >&2; exit 1; }
app="$scratch/EryFlow.app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Helpers" "$app/Contents/Resources"
ditto "$input_app" "$app/Contents/Helpers/InputEngine.app"
hdiutil detach "$mount" >/dev/null
trap - EXIT
stage_done

stage_start '编译 Rust 发布版'
export MACOSX_DEPLOYMENT_TARGET=13.0
cargo build --release --locked --target "$target"
stage_done
stage_start '组装应用、签名并校验'
cp "$root/target/$target/release/eryflow" "$app/Contents/MacOS/EryFlow"
cp README.md THIRD_PARTY.md "$app/Contents/Resources/"
cp assets/icons/EryFlow.icns "$app/Contents/Resources/"
cp "$root/scripts/macos.Info.plist" "$app/Contents/Info.plist"
plutil -lint "$app/Contents/Info.plist"
identity="${ERYFLOW_CODESIGN_IDENTITY:--}"
if [[ "$identity" == '-' ]]; then
  codesign --force --sign - "$app"
else
  codesign --force --options runtime --timestamp --sign "$identity" "$app"
fi
codesign --verify --deep --strict "$app"
stage_done
if [[ "$no_zip" == true ]]; then
  stage_start '输出应用（跳过 ZIP）'
  output_dir="$root/dist/EryFlow-macos-$arch"
  mkdir -p "$output_dir"
  output="$output_dir/EryFlow.app"
  if [[ -e "$output" ]]; then mv "$output" "$scratch/previous.app"; fi
  if ! mv "$app" "$output"; then
    if [[ -e "$scratch/previous.app" ]]; then mv "$scratch/previous.app" "$output"; fi
    exit 1
  fi
  rm -rf "$scratch/previous.app"
else
  stage_start '压缩 ZIP'
  output="$root/dist/EryFlow-macos-$arch.zip"
  ditto -c -k --keepParent "$app" "$output"
fi
stage_done
printf '总耗时：%d 秒\n' "$((SECONDS - total_start))"
echo "已生成：$output"
