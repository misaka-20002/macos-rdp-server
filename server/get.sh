#!/bin/bash
# Builds macOS RDP Server on this Mac and opens its Admin Console, which installs it. Nothing is installed before that.
#   bash get.sh [folder]     the folder for the source, ~/macos-rdp-server if there is none
#
# As a release has it, it gets the source of that release. From a checkout, it builds that one.
#
# macOS runs only signed programs. With an Apple developer certificate, this signs with it, and the name on it can be
# seen on this Mac. Without one, or with SELF_SIGNED=1, it makes a certificate that is only for this Mac; the speaker,
# microphone, camera, passkeys and touch screen are left out then, because macOS wants Apple's for their drivers. DRIVERS=1
# has them anyway, for a Mac whose protections you turned off: docs/setup-guide.md says how.
#
# UNTESTED: nobody has installed it with such a certificate on a real Mac yet, nor run this script on one.
set -euo pipefail

# The release puts them in.
VERSION='' COMMIT=''
SOURCE=https://github.com/misaka-20002/macos-rdp-server.git
OWNER="/Library/Application Support/macrdp-main-service/team"

case "$(defaults read -g AppleLocale 2> /dev/null || true)" in
    zh*) l() { echo "$1"; } ;;
    *) l() { echo "$2"; } ;;
esac
fail() { l "$1" "$2" >&2; exit 1; }

[ "$(uname -s)" = Darwin ] || fail "只能在 Mac 上运行" "This only works on a Mac"
[ "$(id -u)" != 0 ] || fail "不要用 sudo 运行" "Run this without sudo"
[ "$(sw_vers -productVersion | cut -d . -f 1)" -ge 14 ] || fail "需要 macOS 14 或更新" "This needs macOS 14 or later"
export DEVELOPER_DIR="${DEVELOPER_DIR:-/Applications/Xcode.app/Contents/Developer}"
xcodebuild -version > /dev/null 2>&1 ||
    fail "需要完整的 Xcode：从 App Store 安装，打开一次并接受许可" \
        "This needs all of Xcode: install it from the App Store, open it once and accept the license"
[ -x "$(command -v cargo)" ] || PATH="$HOME/.cargo/bin:$PATH"
[ -x "$(command -v cargo)" ] || fail "需要 Rust：按 https://rustup.rs 安装" "This needs Rust: install it from https://rustup.rs"

if [ -n "$COMMIT" ]; then
    folder="${1:-$HOME/macos-rdp-server}"
    if [ -e "$folder" ]; then
        [ "$(git -C "$folder" remote get-url origin 2> /dev/null || true)" = "$SOURCE" ] ||
            fail "$folder 已经有别的东西，请换一个文件夹" "$folder has something else in it: choose another folder"
        [ -z "$(git -C "$folder" status --porcelain)" ] ||
            fail "$folder 里有你改过的文件，没有动它" "$folder has changes of yours: nothing was done to it"
    else
        git init -q "$folder"
        git -C "$folder" remote add origin "$SOURCE"
    fi
    l "正在下载 $VERSION 的源代码…" "Getting the source of $VERSION…"
    # By its hash, so that it is the source that the release was made of, even if the tag is moved.
    git -C "$folder" fetch -q --depth 1 origin "$COMMIT"
    git -C "$folder" checkout -q --detach "$COMMIT"
else
    folder="$(cd "$(dirname "$0")/.." && pwd)"
fi
cd "$folder"

if ! macrdp-kerberos/packaging-kerberos/app-id.sh > /dev/null 2>&1; then
    l "给应用取一个你自己的标识，像倒过来的域名，例如 com.example.macos-rdp-server。以后不要改，否则权限要重新给。" \
        "Choose an ID of your own for the app, like a domain name backwards, for example com.example.macos-rdp-server. Don't change it later, or macOS asks for the permissions again."
    read -r -p "App ID: " id < /dev/tty
    [[ "$id" =~ ^[A-Za-z0-9-]+(\.[A-Za-z0-9-]+)+$ ]] || fail "不能用作标识：$id" "Not an ID: $id"
    echo "$id" > app-id
fi

# An update has to be signed as what is installed.
before="$(cat "$OWNER" 2> /dev/null || true)"
apple="$(security find-identity -v -p codesigning | awk '/Developer ID Application|Apple Development/ { id = $2 } END { print id }')"
own="${SELF_SIGNED:-}"
if [ "${#before}" = 40 ]; then own=1; elif [ -n "$before" ]; then own=0; elif [ -z "$apple" ]; then own=1; fi
if [ "${own:-0}" = 1 ]; then
    [ "${#before}" != 40 ] || [ -n "$(server/trial.sh own)" ] ||
        fail "钥匙串里没有上次签名用的证书，不能更新。请先在 Admin Console 里移除，再重新安装。" \
            "The certificate that signed what is installed isn't in your keychain, so this can't update it. Remove it in the Admin Console first, then install anew."
    server/trial.sh certificate
    CODESIGN_IDENTITY="$(server/trial.sh own)"
    export CODESIGN_IDENTITY DRIVERS="${DRIVERS:-0}"
    l "注意：用自签名证书安装还没有在真机上实测过。请留着另一种进入这台 Mac 的方式。" \
        "Note: nobody has tried an installation with a self-signed certificate on a real Mac yet. Keep another way into this Mac."
    if [ "$DRIVERS" = 1 ]; then
        l "带驱动：只有关掉 macOS 的保护才能运行，见安装指南的“没有付费账户时使用驱动”。" \
            "With the drivers: this only runs with macOS's protections off. See \"The drivers without a paid account\" in the setup guide."
    else
        l "不带驱动。" "Without the drivers."
    fi
    l "用只属于这台 Mac 的证书签名。macOS 问 codesign 能不能使用钥匙时，输入登录密码并选“始终允许”。" \
        "Signing with a certificate that is only for this Mac. When macOS asks whether codesign may use the key, type your login password and choose \"Always Allow\"."
else
    l "用你的 Apple 开发者证书签名，这台 Mac 上能看到上面的名字。" \
        "Signing with your Apple developer certificate. The name on it can be seen on this Mac."
fi

l "正在编译，第一次要很久…" "Building. The first time takes long…"
server/trial.sh build
l "编译好了。在打开的 Admin Console 里安装，步骤见 docs/setup-guide.zh.md 第 4 节。" \
    "Built. Install it in the Admin Console that opens now: see section 4 of docs/setup-guide.md."
open "server/target/main-service/macOS RDP Admin Console.app"
