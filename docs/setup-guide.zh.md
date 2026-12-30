# 配置指南

[English](setup-guide.md)

这份指南从零开始，让几个人用自己的 Active Directory（AD）域账户，通过 Windows 的“远程桌面连接”（mstsc）共用一台 Mac。每个人看到自己的 Mac 桌面，同一时间只有一个人在用。

例子里的名字要换成你自己的：

| 例子 | 是什么 |
|---|---|
| `EXAMPLE.COM`，`EXAMPLE` | 域的名字，以及它的短名 |
| `mac.example.com` | 客户端连接时用的 Mac 名字 |
| `svc-macrdp` | 代表这台 Mac 的服务账户 |
| `ann@EXAMPLE.COM`，`ann` | 一个人的域账户和 Mac 账户 |

> **还在开发中。** 目前只在一台 macOS 27.3.1 的 Mac 上长期跑过，而且那台 Mac 是从旧版升级来的。从零安装的完整流程还没有在真机上走过。第一次配置时，请确保有人能到 Mac 跟前，或者留着另一种远程方式。

## 1. 准备

**Mac**

- macOS 14 或更新。触摸屏的多指操作要 macOS 27。
- 完整的 Xcode（只有命令行工具不够）和 [Rust](https://rustup.rs)。
- 钥匙串里有 Apple 开发者证书（Developer ID Application 或 Apple Development），在 Xcode → Settings → Accounts 里建立。
- 一个管理员账户。共用的每个人还要有自己的 Mac 账户。
- 接电源，最好用网线。

**域**

- 本地 AD 域，以及能新建账户、设置 SPN 的权限。只有 Entra ID、没有本地 AD 不行。
- Mac 能连到域控制器的 88 端口。Mac 不用加入域。
- Mac 和域控制器的时间相差不能超过 5 分钟。

**客户端**

- 能连到域控制器的 Windows 电脑，用域账户登录。
- 能连到 Mac 的 TCP 3389 端口。这个服务不用 UDP。

没有 AD 的话，这个服务用不了。一个人用可以改用旧的单人版，见 [README](../README.md) 里的 “A separate password”。

## 2. 在域控制器上

以下命令在域控制器上用**管理员身份**的 PowerShell 运行。

**2.1 DNS**

给 Mac 加一条 A 记录，让 `mac.example.com` 指向它的地址。地址最好固定。

**2.2 服务账户**

新建一个只给这台 Mac 用的普通用户账户，不要用某个人的账户。密码随便填一个长的，下一步会换成随机密码。

```powershell
New-ADUser -Name svc-macrdp -SamAccountName svc-macrdp -Enabled $true -PasswordNeverExpires $true -KerberosEncryptionType AES256 -AccountPassword (Read-Host -AsSecureString "Password")
```

服务只接受 AES256 密钥，所以 `-KerberosEncryptionType AES256` 不能省。

**2.3 keytab**

keytab 是 Mac 用来验证客户端的密钥文件。

```powershell
ktpass /princ TERMSRV/mac.example.com@EXAMPLE.COM /mapuser EXAMPLE\svc-macrdp /crypto AES256-SHA1 /ptype KRB5_NT_PRINCIPAL /pass +rndPass /out macrdp.keytab
```

- `TERMSRV` 和 `@` 后面的域名用大写，Mac 的名字用小写。
- 问要不要重设账户密码时，回答 `y`。
- 这条命令会把账户密码换成随机的，并把 SPN 加到账户上。**以后每次重新运行，旧的 keytab 都会失效。** 改这个账户的密码也一样。
- 一个 keytab 里只放一个名字。

检查 SPN 是否加上了：

```powershell
setspn -L svc-macrdp
```

应该看到 `TERMSRV/mac.example.com`。

**2.4 别的名字（可选）**

如果客户端还要用另一个名字连接，先给它加 DNS 记录，再加 SPN。keytab 不用重做：

```powershell
setspn -S TERMSRV/othername.example.com svc-macrdp
```

如果要用短名（`mac`）连接，也这样加上 `TERMSRV/mac`。

**2.5 把 keytab 拿到 Mac 上**

> **keytab 等同于密码。** 拿到它的人可以冒充任何域用户登录这台 Mac。用加密的方式传送，不要用邮件或聊天工具。装好后，把域控制器、U 盘和下载文件夹里的副本都删掉。

## 3. 在 Mac 上编译

目前没有可以下载的版本，要自己编译。

```bash
git clone https://github.com/misaka-20002/macos-rdp-server.git
```

```bash
cd macos-rdp-server
```

**3.1 你自己的 App ID**

App ID 只能属于一个开发者团队，所以仓库里没有写，要自己取一个。按倒过来的域名写，以后不要再改，否则 macOS 会当成另一个应用，权限要重新给：

```bash
echo com.example.macos-rdp-server > app-id
```

完整版（见下一步）还要给它打开一项能力：在开发者网站的 [Identifiers](https://developer.apple.com/account/resources/identifiers/list) 里新建这个 App ID，勾选 **HID Virtual Device**。其余的 Xcode 会自己登记。

**3.2 “macOS RDP Server” 应用**

新服务用到它带的扬声器、麦克风、摄像头、通行密钥和触摸屏驱动。**先装它，再编译服务**，因为服务要用它的签名描述文件。

```bash
macrdp-kerberos/packaging-kerberos/make-app.sh
```

完整版要付费的 Apple 开发者账户。没有的话，或者因为签名编译失败时，用不带这些驱动的版本：

```bash
PASSKEYS=0 macrdp-kerberos/packaging-kerberos/make-app.sh
```

这样就没有麦克风、摄像头和通行密钥，手指当作鼠标用；Mac 自己的扬声器也会一起出声。画面、键盘、鼠标、剪贴板、磁盘、打印机和声音不受影响。

这个应用里面还有旧的单人版服务。**不用点它的“启动”，也不要打开“登录时启动”**，否则它会占用 3389。

**3.3 服务和设置窗口**

```bash
server/trial.sh build
```

## 4. 在 Mac 上安装

打开设置窗口：

```bash
open "server/target/main-service/macOS RDP Setup.app"
```

**4.1 填写并安装**

| 栏目 | 填什么 |
|---|---|
| 客户端用的名字 | `mac.example.com`。几个名字用逗号隔开 |
| 端口 | 全新安装填 `3389`。如果以前装过旧的多人入口，先留着 `3393`，见 4.5 |
| 域控制器 | 平时留空，会通过 DNS 自动查找。找不到时填一台域控制器的名字 |
| Keytab | 选第 2 步的文件 |

点“安装…”，输入管理员密码。macOS 问是否允许接受网络连接时，选“允许”。

**4.2 权限**

在“系统设置 → 隐私与安全性”里给 **macOS RDP Server** 打开这两项：

- **屏幕与系统音频录制**
- **辅助功能**。macOS 27.0 到 27.2 叫“设备控制与数据访问”，27.3 起叫“系统与 App 保护覆盖”

每台 Mac 只要给一次，对所有账户都有效。然后回到设置窗口点“重新检查”。

**4.3 扬声器、麦克风和摄像头（可选）**

打开 `/Applications/macOS RDP Server.app`，在“插件”里分别点“安装”，再按提示到系统设置里允许。

**4.4 Windows 键盘习惯（可选）**

想让 Ctrl+C、Ctrl+V 当作 ⌘C、⌘V 用，并打开 Win+E 等快捷键，就先运行下面两条，再在设置窗口点一次“应用设置…”。已经有设置文件时不会覆盖它。

```bash
mkdir -p ~/"Library/Application Support/macOS RDP Server"
```

```bash
cp -n "/Applications/macOS RDP Server.app/Contents/Resources/default-arguments" ~/"Library/Application Support/macOS RDP Server/arguments"
```

这个设置对所有人生效，取自点“应用设置…”的那个 Mac 账户。

**4.5 从旧的多人入口换过来**

只有以前用 `front-door.sh` 装过旧入口才需要这一步。先在 3393 上连接，试到满意，再在设置窗口的“平常的端口 3389”里点“接管…”，然后用 3389 重新连接。10 分钟内没有人打开桌面，就会自动退回旧入口。

## 5. 让人连接

**5.1 Mac 账户**

在“系统设置 → 用户与群组”里给每个人建一个账户。普通账户就行，只有要用客户端打印机的人必须是管理员。

不要沿用已删除账户的用户 ID：我们遇到过这样的新账户第一次登录停在空白桌面。需要时可以自己指定一个没用过的 ID：

```bash
sudo sysadminctl -addUser ann -fullName "Ann" -UID 510 -password -
```

**5.2 对应到域账户**

在设置窗口的“允许别人连接”里选 Mac 账户 `ann`，填域账户 `ann@EXAMPLE.COM`，点“添加…”。

> 设置了 Platform SSO 的 Mac 账户会自动对应到它的域账户。其中的**管理员不用添加就能远程连接**。

**5.3 登录卡（建议）**

macOS 解锁桌面时要 Mac 密码，光有域账户不够。登录卡是一张软件做的智能卡，替每个人完成这一步。

先装读卡器，每台 Mac 一次：

```bash
macrdp-kerberos/packaging/install-ifd-handler.sh --no-usb
```

再在设置窗口的“检查”里，点那个账户旁边的“制作登录卡…”。窗口下方会显示一个 PIN，macOS 弹出窗口要 PIN 时输入它。这个窗口只出现在 Mac 屏幕正在显示的桌面上。

登录卡的密钥存在只有 root 能读的文件夹里。能读到它的人就能登录这些 Mac 账户。

**5.4 第一次登录**

每个人第一次连接，以及 Mac 重启或自己注销之后，都要在 Mac 的登录界面输入一次 Mac 密码。登录卡只能重新打开已经在运行的桌面。新账户还会先看到 macOS 的设置助理。

macOS 可能在登录界面上问是否允许录制屏幕，选“允许”。

## 6. 检查

设置窗口的“检查”里应该没有红叉。也可以用终端：

```bash
server/trial.sh check
```

黄色感叹号不影响连接，例如文件保险箱已打开、Mac 会睡眠（点“修复…”可以关掉睡眠）。

## 7. 在 Windows 上连接

1. 打开“远程桌面连接”（`mstsc`），计算机填 `mac.example.com`。**要用名字，不能用 IP 地址**，因为 Kerberos 认的是名字。
2. 要用的设备在“显示选项 → 本地资源”里勾选：

| 要用 | 在哪里 | `.rdp` 文件里 |
|---|---|---|
| 剪贴板和复制文件 | 剪贴板 | `redirectclipboard:i:1` |
| 磁盘 | 详细信息 → 驱动器 | `drivestoredirect:s:*` |
| 打印机 | 打印机 | `redirectprinters:i:1` |
| 麦克风 | 远程音频 → 设置 → 从此计算机进行录制 | `audiocapturemode:i:1` |
| 摄像头 | 详细信息 → 视频捕获设备 | `camerastoredirect:s:*` |
| 通行密钥和安全密钥 | 详细信息 → WebAuthn | `redirectwebauthn:i:1` |

连接后才插上的 U 盘，要另外勾选“驱动器”里的“稍后插入的驱动器”。

3. 点“连接”，用域账户登录。

想用当前登录 Windows 的身份（包括 Windows Hello 企业版），不再输入密码：

```bat
mstsc /remoteGuard /v:mac.example.com
```

Mac 的证书是自签名的。如果第一次连接时有证书警告，先核对指纹再接受。在 Mac 上查看：

```bash
sudo openssl x509 -noout -fingerprint -sha256 -in "/Library/Application Support/macrdp-main-service/private/cert/cert.pem"
```

## 8. 日常使用

- **断开**：直接关掉窗口就行。桌面会马上锁上，程序继续运行。
- **别人在用**：会看到一页说明，可以请对方让出。对方有 30 秒，不回答就算同意。对方的程序继续运行。
- **更新**：先退出设置窗口，运行 `git pull`，按第 3 步重新编译（应用没有改动时只要 3.3），再打开设置窗口点“更新…”。所有人会断开；端口、名字、keytab、证书和名单都会保留。
- **重启 Mac**：文件保险箱打开时，重启后要有人在 Mac 跟前输入一次密码，之后才能远程连接。人不在时不要重启，也留意自动更新。
- **不再让某人连接**：普通账户移出远程用户组：

  ```bash
  sudo dseditgroup -o edit -d ann -t user macrdp_remote_users
  ```

  管理员不靠这个组就有权限。要从名单里删掉那一行；用 Platform SSO 对应的，要停用账户或取消它的管理员身份。

  ```bash
  sudo nano "/Library/Application Support/macrdp-main-service/users"
  ```

  两种做法都从下一次连接起生效。要让正在连接的人立刻断开，在设置窗口点一次“应用设置…”。

## 9. 出问题时

先看设置窗口的“检查”，它会说哪里不对、怎么办。

| 现象 | 可能的原因 |
|---|---|
| 客户端找不到 Mac | DNS 记录不对；Mac 在睡眠；重启后还没人输入文件保险箱密码；防火墙挡了 3389 |
| 登录被拒绝，反复要密码 | 用了 IP 地址；这个名字没有 SPN，或没填在“客户端用的名字”里；客户端连不到域控制器 |
| 检查说“找不到域的域控制器” | Mac 用的不是域的 DNS 服务器，或到不了 88 端口。也可以在“域控制器”里直接填 |
| 检查说“域不接受这台 Mac 的 keytab” | 服务账户改过密码、被停用，或 `ktpass` 又运行过。重做 2.3，再选新的 keytab |
| 连接服务启动不了，说 keytab 里没有 AES256 密钥 | `ktpass` 没有用 `/crypto AES256-SHA1` |
| 时钟相差超过 5 分钟 | 在“系统设置 → 通用 → 日期与时间”里打开自动设置 |
| “您不能使用这台 Mac” | 这个域账户没有对应的 Mac 账户，或没有远程登录权限，见 5.2 |
| 每次都要输入 Mac 密码 | 没有登录卡或读卡器，见 5.3 |
| 换过新旧服务后，mstsc 说服务器证书不对（0x907） | 新旧服务的证书不同。关掉 mstsc 重新连接，核对指纹 |
| 没有画面，或不能操作 | 权限没给全，见 4.2。macOS 大版本更新后可能要重新给 |

日志在 `/Library/Logs/macrdp-main-service/`，时间是 UTC：

| 文件 | 内容 |
|---|---|
| `connection.log` | 连接和登录 |
| `manager.log` | 谁在用、换人、解锁 |
| `agent-<用户 ID>.log` | 那个人的桌面。`agent-0.log` 是登录界面 |

> 日志里有账户名、主机名，还可能有登录票据。公开贴出来之前先删掉这些内容。

## 10. 退回和移除

- **退回旧的多人入口**：设置窗口 → “退回旧服务…”。
- **移除服务**：先撤掉每个人的登录卡：

  ```bash
  sudo "/Library/Application Support/macrdp-main-service/manager" card unpair ann
  ```

  再在设置窗口点“移除…”，最后移除读卡器：

  ```bash
  macrdp-kerberos/packaging/install-ifd-handler.sh --uninstall
  ```

  日志会留下。不再用这台 Mac 时，把域里的 `svc-macrdp` 账户也停用或删掉。

## 参考

- [ktpass](https://learn.microsoft.com/en-us/windows-server/administration/windows-commands/ktpass)、[setspn](https://learn.microsoft.com/en-us/previous-versions/windows/it-pro/windows-server-2012-r2-and-2012/cc731241(v=ws.11))、[RDP 文件属性](https://learn.microsoft.com/en-us/azure/virtual-desktop/rdp-properties)
- 服务的结构：[server/README.md](../server/README.md)，[设计文档](main-service-design.zh.md)
