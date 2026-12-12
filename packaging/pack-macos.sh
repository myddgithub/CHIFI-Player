#!/usr/bin/env bash
# Build + zip CHIFI .app for macOS (local, no GitHub Actions).
#   cd to the repository root (this project)
#   ./packaging/pack-macos.sh            # native arch only
#   ./packaging/pack-macos.sh --all      # arm64 + x86_64 (needs both targets)
#   ./packaging/pack-macos.sh --skip-build
#
# Upload to existing Release (e.g. 0.2.7):
#   ./packaging/release-local.sh hifi-player-v0.2.7

set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

ALL=0
SKIP_BUILD=0
for arg in "$@"; do
  case "$arg" in
    --all) ALL=1 ;;
    --skip-build) SKIP_BUILD=1 ;;
    -h|--help)
      sed -n '2,10p' "$0"
      exit 0
      ;;
  esac
done

ver=$(sed -n 's/^version *= *"\([^"]*\)".*/\1/p' Cargo.toml | head -1)
ver=${ver:-0.0.0}
export MACOSX_DEPLOYMENT_TARGET="${MACOSX_DEPLOYMENT_TARGET:-11.0}"

native=$(uname -m)
if [[ "$native" == "arm64" ]]; then
  NATIVE_TARGET=aarch64-apple-darwin
  NATIVE_ZIP=CHIFI-Player-${ver}-macos-arm64
  NATIVE_LABEL="Apple Silicon / arm64"
else
  NATIVE_TARGET=x86_64-apple-darwin
  NATIVE_ZIP=CHIFI-Player-${ver}-macos-x86_64
  NATIVE_LABEL="Intel / x86_64"
fi

if ! command -v cargo >/dev/null 2>&1; then
  echo "缺少 cargo/rustup。在本机 Mac 先装 Rust，再重新运行本脚本：" >&2
  echo "  curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y" >&2
  echo "  source \"\$HOME/.cargo/env\"" >&2
  echo "详见 HANDOFF-MACOS.md" >&2
  exit 1
fi

# Build+package pairs: "target|zip_name|label"
PAIRS=()
if [[ "$ALL" == "1" ]]; then
  PAIRS=(
    "aarch64-apple-darwin|CHIFI-Player-${ver}-macos-arm64|Apple Silicon / arm64"
    "x86_64-apple-darwin|CHIFI-Player-${ver}-macos-x86_64|Intel / x86_64"
  )
  if command -v rustup >/dev/null 2>&1; then
    rustup target add aarch64-apple-darwin x86_64-apple-darwin >/dev/null || true
  else
    echo "警告: 未找到 rustup，跳过 target add；若交叉编译失败请先安装 rustup。" >&2
  fi
else
  PAIRS=("${NATIVE_TARGET}|${NATIVE_ZIP}|${NATIVE_LABEL}")
fi

make_icns() {
  local dest="$1"
  mkdir -p "$dest"
  if [[ -d assets/icon.iconset ]]; then
    iconutil -c icns assets/icon.iconset -o "$dest/AppIcon.icns"
  elif [[ -f assets/icon-512.png ]]; then
    tmpicon=$(mktemp -d)
    mkdir -p "$tmpicon/AppIcon.iconset"
    sips -z 512 512 assets/icon-512.png --out "$tmpicon/AppIcon.iconset/icon_512x512.png" >/dev/null
    sips -z 256 256 assets/icon-512.png --out "$tmpicon/AppIcon.iconset/icon_256x256.png" >/dev/null
    iconutil -c icns "$tmpicon/AppIcon.iconset" -o "$dest/AppIcon.icns"
    rm -rf "$tmpicon"
  elif [[ -f assets/icon.png ]]; then
    tmpicon=$(mktemp -d)
    mkdir -p "$tmpicon/AppIcon.iconset"
    sips -z 512 512 assets/icon.png --out "$tmpicon/AppIcon.iconset/icon_512x512.png" >/dev/null
    sips -z 256 256 assets/icon.png --out "$tmpicon/AppIcon.iconset/icon_256x256.png" >/dev/null
    iconutil -c icns "$tmpicon/AppIcon.iconset" -o "$dest/AppIcon.icns"
    rm -rf "$tmpicon"
  fi
}

package_one() {
  local target="$1" zip_name="$2" arch_label="$3"
  local bin="target/${target}/release/hifi_player"
  if [[ ! -f "$bin" ]]; then
    echo "missing $bin" >&2
    return 1
  fi
  local app="dist/${zip_name}/CHIFI Player.app"
  rm -rf "dist/${zip_name}"
  mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
  cp "$bin" "$app/Contents/MacOS/CHIFI Player"
  chmod +x "$app/Contents/MacOS/CHIFI Player"
  make_icns "$app/Contents/Resources"
  cp 构建说明.txt "dist/${zip_name}/使用说明.txt"
  if [[ -f CHANGELOG.txt ]]; then cp CHANGELOG.txt "dist/${zip_name}/CHANGELOG.txt"; fi
  cat > "$app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleDevelopmentRegion</key><string>zh_CN</string>
  <key>CFBundleExecutable</key><string>CHIFI Player</string>
  <key>CFBundleIdentifier</key><string>com.chifi.app</string>
  <key>CFBundleInfoDictionaryVersion</key><string>6.0</string>
  <key>CFBundleName</key><string>CHIFI Player</string>
  <key>CFBundleDisplayName</key><string>CHIFI Player</string>
  <key>CFBundleIconFile</key><string>AppIcon</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>${ver}</string>
  <key>CFBundleVersion</key><string>${ver}</string>
  <key>LSMinimumSystemVersion</key><string>11.0</string>
  <key>LSApplicationCategoryType</key><string>public.app-category.music</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>NSHumanReadableCopyright</key><string>Copyright © CHIFI Player</string>
</dict>
</plist>
PLIST
  plutil -lint "$app/Contents/Info.plist"
  codesign --force --deep --sign - "$app"
  codesign --verify --verbose=2 "$app" || true
  xattr -cr "$app" || true
  cat > "dist/${zip_name}/README.txt" <<EOF
CHIFI Player v${ver} (macOS ${arch_label})
==========================================
请下载与本机芯片匹配的包：Apple Silicon 用 arm64，Intel 用 x86_64。
1. 解压后打开 CHIFI Player.app
2. 若提示「已损坏」：xattr -cr "/解压路径/CHIFI Player.app"
3. 若提示身份不明：系统设置 → 隐私与安全性 → 仍要打开

资料库仍在：~/Library/Application Support/HiFiPlayer/
详见 使用说明.txt 与 CHANGELOG.txt。
本机打包：./packaging/pack-macos.sh
上传：./packaging/release-local.sh hifi-player-v${ver}
EOF
  ( cd dist && ditto -c -k --sequesterRsrc --keepParent "${zip_name}" "${zip_name}.zip" )
  echo "==> OK  dist/${zip_name}.zip"
}

mkdir -p dist
ok=0
fail=0
for pair in "${PAIRS[@]}"; do
  IFS='|' read -r target zip_name arch_label <<<"$pair"
  if [[ "$SKIP_BUILD" != "1" ]]; then
    echo "==> cargo build --release --target $target"
    if ! cargo build --release --target "$target"; then
      echo "==> FAIL build $target（跳过打包；代理/网络问题可先 unset http_proxy https_proxy ALL_PROXY，或只打本机：去掉 --all）" >&2
      fail=$((fail + 1))
      continue
    fi
  fi
  if package_one "$target" "$zip_name" "$arch_label"; then
    ok=$((ok + 1))
  else
    fail=$((fail + 1))
  fi
done

if [[ "$ok" -eq 0 ]]; then
  echo "==> 没有打出任何 zip" >&2
  exit 1
fi
echo "==> done v${ver}  (${ok} ok, ${fail} failed)"
if [[ "$fail" -gt 0 ]]; then
  exit 1
fi

