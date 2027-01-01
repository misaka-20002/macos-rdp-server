# 配置指南

[English](setup-guide.md)

这份指南从零开始，让几个人通过 Windows 的“远程桌面连接”（mstsc）共用一台 Mac。每个人看到自己的 Mac 桌面，同一时间只有一个人在用。

登录有两种，同一时间只能用一种：

| | 域账户（默认） | 本地认证 |
|---|---|---|
| 需要 | 本地 Active Directory（AD） | 不需要域 |
| 登录用 | 域账户，Kerberos | Mac 账户名和一个单独的远程密码，NTLM |
| `mstsc /remoteGuard`、Windows Hello 企业版 | 可以 | 不行 |
| 安全 | 更好 | 差一些，见下面 |

有域就用域账户。NTLM 是旧协议：存在 Mac 上的密码哈希一旦泄露，就可以直接用来登录，弱密码也容易被猜出来。微软还打算[在下一个大版本的 Windows 里默认关掉 NTLM](https://techcommunity.microsoft.com/blog/windows-itpro-blog/retiring-ntlm-frequently-asked-questions/4550522)。所以用本地认证时，不要把 3389 端口开放到互联网，只在局域网或 VPN 里用。本地认证还没有用真的 mstsc 试过。

例子里的名字要换成你自己的：

| 例子 | 是什么 |
|---|---|
| `EXAMPLE.COM` | 域的名字 |
| `mac.example.com` | 客户端连接时用的 Mac 名字 |
| `MAC-RDP` | 这台 Mac 在域里的计算机账户 |
| `ann@EXAMPLE.COM`，`ann` | 一个人的域账户和 Mac 账户 |

> **还在开发中。** 目前只在一台 macOS 27.3.1 的 Mac 上长期跑过。从零安装的完整流程还没有在真机上走过。第一次配置时，请确保有人能到 Mac 跟前，或者留着另一种远程方式。

## 1. 准备

**Mac**

- macOS 14 或更新。触摸屏的多指操作要 macOS 27。
- 完整的 Xcode（只有命令行工具不够）和 [Rust](https://rustup.rs)。
- 要用驱动（扬声器、麦克风、摄像头、通行密钥、触摸屏）的话：付费的 Apple 开发者账户，以及钥匙串里它的证书，在 Xcode → Settings → Accounts 里建立。没有的话，用 3.2 里自己做的证书签名。
- 一个管理员账户。共用的每个人还要有自己的 Mac 账户。
- 接电源，最好用网线。

**域**（用本地认证就跳过这一段和第 2 步）

- 本地 AD 域，以及一个能把电脑加入域的账户。只有 Entra ID、没有本地 AD 不行。
- Mac 能连到域控制器的 88、389 和 464 端口，并使用域的 DNS 服务器。macOS 本身不用加入域。
- Mac 和域控制器的时间相差不能超过 5 分钟。

**客户端**

- Windows 电脑。用域账户登录时，它也要能连到域控制器。
- 能连到 Mac 的 TCP 3389 端口。UDP 3389 端口只用于“画面走 UDP”，它还在试验，默认关闭。

## 2. DNS

在域的 DNS 里给 Mac 加一条 A 记录，让 `mac.example.com` 指向它的地址。地址最好固定。如果客户端还要用别的名字，也各加一条。

域里不用再准备别的：Mac 的计算机账户在安装时建立。

本地认证用不着 DNS：也可以直接用 Mac 的 IP 地址连接。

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

下一步的驱动还要给它打开一项能力：在开发者网站的 [Identifiers](https://developer.apple.com/account/resources/identifiers/list) 里新建这个 App ID，勾选 **HID Virtual Device**。其余的 Xcode 会自己登记。

**3.2 服务、驱动和两个应用**

```bash
server/trial.sh build
```

扬声器、麦克风、摄像头、通行密钥和触摸屏的驱动要付费的 Apple 开发者账户。因为签名编译失败时，按下面的办法不带它们编译。

**没有 Apple 开发者证书时**，先自己做一张。它只用于这台 Mac，上面没有人名。这个办法是新的，还没有在真机上走过：

```bash
server/trial.sh certificate
```

macOS 问 `codesign` 能不能使用钥匙时，输入登录密码并选“始终允许”。这张证书（“钥匙串访问”里的“macOS RDP self-signed”）要留着：用它签名装上的，只有用它签名的版本才能更新。谁能用它的私钥，谁就能做出被服务当成自己人的程序。

不带驱动编译：

```bash
DRIVERS=0 server/trial.sh build
```

这样就没有麦克风、摄像头和通行密钥，手指当作鼠标用；Mac 自己的扬声器也会一起出声。画面、键盘、鼠标、剪贴板、磁盘、打印机和声音不受影响。

**3.3 没有付费账户时使用驱动**

有付费账户，或者不需要驱动的，跳过这一节。macOS 只加载苹果许可过的驱动，除非你关掉它的保护。Mac 是你的，由你决定，但代价是真的：恶意程序拿到管理员权限后就能改动 macOS 本身，Apple Pay、iPhone 应用等一些功能会停用。别的程序也能冒充本服务使用扬声器和麦克风驱动。

**还没有人用本项目走过这个流程。** 步骤来自加载同类驱动的其他项目（[macOS 26 上的 DriverKit](https://github.com/userface800/userface800)、[macOS 27 上的 DriverKit](https://github.com/kirilltihonovskywork-hash/lan7500-macos)、[摄像头](https://github.com/CarGuo/iOS-Simulator-Camera-Extend)）。macOS 自带窗口里的通行密钥没有找到任何先例；浏览器仍可能认出随触摸屏一起的虚拟安全密钥。

必须有人**在 Mac 跟前**操作，不能远程：要进恢复模式，还要重启几次；开着 FileVault 时，每次重启后都要有人输入密码。

1. 关机，按住电源键直到出现启动选项，选“选项”。从“实用工具”菜单打开“启动安全性实用工具”，选“降低安全性”，并允许用户管理内核扩展。再从同一个菜单打开“终端”，运行下面这条，然后重启：

   ```bash
   csrutil disable
   ```

2. 先看有没有已经设置的启动参数。有的话要保留，和新的写在同一对引号里：

   ```bash
   nvram boot-args
   ```

   ```bash
   sudo nvram boot-args="-arm64e_preview_abi"
   ```

   然后重启。

3. 让 macOS 接受苹果没有检查过的驱动。其中一个项目说每次重启后都要重新运行：

   ```bash
   sudo systemextensionsctl developer on
   ```

4. 按 3.2 做好证书，再带着驱动编译：

   ```bash
   DRIVERS=1 server/trial.sh build
   ```

   用发布里的脚本时，是 `SELF_SIGNED=1 DRIVERS=1 bash get.sh`。

5. 按第 4 节安装，在 Admin Console 里打开驱动，并在系统设置里允许。这里应该显示 `[activated enabled]`：

   ```bash
   systemextensionsctl list
   ```

如果摄像头能用，扬声器和麦克风却不行：这几个项目对启动参数的说法不一致。macOS 27 的那个用 `amfi_get_out_of_my_way=0x1`，它会关掉整个 macOS 的权限检查；macOS 26 的那个说加了它驱动反而起不来。第一个参数不行时再换成它。

**只要触摸屏**的话简单些：只做第 1 步，然后用 `DRIVERS=0 VIRTUAL_HID=1 server/trial.sh build` 编译。

**要恢复原样**，请按这个顺序，否则桌面部分会启动不了：先在 Admin Console 里关掉驱动，用 `DRIVERS=0` 编译并更新；再运行 `sudo systemextensionsctl developer off` 和 `sudo nvram -d boot-args`（原来有参数的就改回原来的）；最后在恢复模式里运行 `csrutil enable`，并改回“完整安全性”。

SIP 完全开着时，安装程序会拒绝带这种驱动的版本。

## 4. 在 Mac 上安装

打开 Admin Console：

```bash
open "server/target/main-service/macOS RDP Admin Console.app"
```

**4.1 填写、选登录方式并安装**

先填左边的“服务”：

| 栏目 | 填什么 |
|---|---|
| 客户端用的名字 | `mac.example.com`。几个名字用逗号隔开 |
| 端口 | `3389` |
| 域控制器 | 平时留空，会通过 DNS 自动查找。找不到时填一台域控制器的名字 |
| 空闲多久后断开、每次最多连接 | 默认不限。到时间前 2 分钟会提醒；断开后程序继续运行 |

再在“登录”里选登录方式。

**用本地认证**：打开“本地认证”开关，点“安装…”，再输入 Mac 的管理员密码，然后继续 4.2。

**用域账户**：开关保持关闭，填写下面这些：

| 栏目 | 填什么 |
|---|---|
| Mac 的名字、域 | `mac.example.com`，`EXAMPLE.COM` |
| 账户名 | 在域里新建的账户，最多 15 个字符，例如 `MAC-RDP` |
| 域管理员、密码 | 能把电脑加入域的账户。只用这一次，不会保存 |

点“加入并安装…”，再输入 Mac 的管理员密码。macOS 问是否允许接受网络连接时，选“允许”。

> 不想在 Mac 上输入域管理员的密码，就展开下面一行，点“生成命令”，在域控制器上用管理员身份的 PowerShell 运行它，然后马上点“安装…”。

Mac 会自己保管这个账户的密码，每 30 天更换一次。以后加了别的名字，先点“应用设置…”，再点“重新加入…”。

**以后要换登录方式**：拨动这个开关，按提示加入域或者先给自己设置远程密码，再点“换成这种登录方式…”。所有人会断开，原来的登录方式随后不能用。10 分钟内没有人用新的方式连进桌面，就自动换回来。

**4.2 权限**

在“系统设置 → 隐私与安全性”里打开这个服务，两项都要。它在列表里叫 **macOS RDP**，以前装过旧版的可能还叫 macOS RDP Setup、macOS RDP Server 或 Session Agent：

- **屏幕与系统音频录制**
- **辅助功能**。macOS 27.0 到 27.2 叫“设备控制与数据访问”，27.3 起叫“系统与 App 保护覆盖”

每台 Mac 只要给一次，对所有账户都有效。然后回到 Admin Console 点右上角的“重新检查”。

**4.3 扬声器、麦克风、摄像头和通行密钥（可选）**

安装时，两个应用会放进 `/Applications`：**macOS RDP Admin Console** 给管理员用，**macOS RDP** 给每个人用。以后就从那里打开。在 Admin Console 的“设备”里分别给扬声器和麦克风、摄像头点“安装…”，再按提示到系统设置里允许。通行密钥在系统设置 → 通用 → 自动填充与密码里打开，每个账户各开一次。

## 5. 让人连接

**5.1 Mac 账户**

在“系统设置 → 用户与群组”里给每个人建一个账户。普通账户就行，只有要用客户端打印机的人必须是管理员。

不要沿用已删除账户的用户 ID：我们遇到过这样的新账户第一次登录停在空白桌面。需要时可以自己指定一个没用过的 ID：

```bash
sudo sysadminctl -addUser ann -fullName "Ann" -UID 510 -password -
```

**5.2 对应到域账户，或设置远程密码**

在 Admin Console 的“用户”里选 Mac 账户 `ann`，填域账户 `ann@EXAMPLE.COM`，点“添加…”。

用本地认证时，这里改为给 `ann` 设置**远程密码**，点“设置密码…”。它只用来远程登录，至少 12 个字符，不能和 Mac 密码相同，设好马上生效。终端里也可以：

```bash
sudo "/Library/Application Support/macrdp-main-service/service.sh" password ann
```

> 设置了 Platform SSO 的 Mac 账户会自动对应到它的域账户。其中的**管理员不用添加就能远程连接**。如果又在这里给这个 Mac 账户加了域账户，就只认加上的，Platform SSO 的那个不再算数。

**5.3 快捷键（每个人自己选）**

每个人在自己的桌面上打开 `/Applications/macOS RDP.app`，选哪些 Windows 快捷键有效，以及滚轮的方向。只对自己的账户生效，马上生效，不用管理员密码。开始时，Ctrl+C、Ctrl+V 等当作 ⌘C、⌘V 用，Win+E 等快捷键也打开着。

**5.4 登录卡（建议）**

macOS 解锁桌面时要 Mac 密码，光有域账户不够。登录卡是一张软件做的智能卡，替每个人完成这一步。

在 Admin Console 的“用户”里，点那个账户旁边的“制作登录卡…”。窗口下方会显示一个 PIN，macOS 弹出窗口要 PIN 时输入它。第一次还会装上读卡器。这个窗口只出现在 Mac 屏幕正在显示的桌面上。

登录卡的密钥存在只有 root 能读的文件夹里。能读到它的人就能登录这些 Mac 账户。

**5.5 第一次登录**

每个人第一次连接，以及 Mac 重启或自己注销之后，都要在 Mac 的登录界面输入一次 Mac 密码。登录卡只能重新打开已经在运行的桌面。新账户还会先看到 macOS 的设置助理。

macOS 可能在登录界面上问是否允许录制屏幕，选“允许”。

## 6. 检查

Admin Console 的“状态”和“用户”里应该没有红叉。也可以用终端：

```bash
server/trial.sh check
```

黄色感叹号不影响连接，例如文件保险箱已打开、Mac 会睡眠（点“修复…”可以关掉睡眠）。

## 7. 在 Windows 上连接

1. 打开“远程桌面连接”（`mstsc`），计算机填 `mac.example.com`。用域账户登录时**要用名字，不能用 IP 地址**，因为 Kerberos 认的是名字。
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

有几块显示器的话，在“显示”里勾选“将我的所有监视器用于远程会话”（`use multimon:i:1`），Mac 就给每一块各开一个显示器。

3. 点“连接”。用本地认证时，填 Mac 账户名和远程密码就行。如果 Windows 说不能使用保存的凭据，就每次输入。

   用域账户时，用域账户登录。有的 Windows 电脑这样连不会使用 Kerberos，登录会被拒绝，这时用下面的命令。

只对域账户：用当前登录 Windows 的账户（包括 Windows Hello 企业版），不再输入密码。这种方式一定使用 Kerberos：

```bat
mstsc /remoteGuard /v:mac.example.com
```

Mac 的证书一开始是它自己签名的。如果第一次连接时有证书警告，先核对指纹再接受：Admin Console 的“状态”里有。

### 换成自己的证书

不想看到警告的话，可以换上客户端本来就相信的证书，例如域的证书颁发机构（AD CS）签发的。在 Admin Console 的“服务 → 证书”里，两种办法选一种：

- **请求**（私钥不离开这台 Mac）：点“生成请求…”存成文件，拿到装有 AD CS 工具的 Windows 电脑上，用能申请这个模板的账户运行下面的命令，再在 Admin Console 里选它发回来的 `mac.cer`。模板要允许在请求里写名字，例如“Web 服务器”。

  ```bat
  certreq -submit -attrib "CertificateTemplate:WebServer" "macOS RDP.csr" mac.cer
  ```

- **.pfx 文件**：在别处导出的证书，带私钥和密码。

证书的用途里要有“服务器身份验证”，名字要和客户端用的一样。换证书会断开正在用的人，换上以后要在 10 分钟内有人连进桌面，不然自动换回原来的。它不会自己续期：到期前 30 天“状态”里会提醒，那时再走一遍。到期以后服务下次启动时，先用 Mac 自己签名的顶上，还能连接，只是警告又会出现。

## 8. 日常使用

- **断开**：直接关掉窗口就行。桌面会马上锁上，程序继续运行。
- **别人在用**：会看到一页说明，可以请对方让出。对方有 30 秒，不回答就算同意。对方的程序继续运行。
- **更新**：先退出 Admin Console，运行 `git pull`，按 3.2 重新编译，再像第 4 步那样打开编译出来的 Admin Console，点“更新…”。所有人会断开；端口、名字、计算机账户、证书和名单都会保留。更新后要在 10 分钟内有人连进桌面，不然会自动换回原来的版本和设置；记录在 `/Library/Logs/macrdp-main-service/update.log`。
- **重启 Mac**：文件保险箱打开时，重启后要有人在 Mac 跟前输入一次密码，之后才能远程连接。人不在时不要重启，也留意自动更新。
- **不再让某人连接**：在 Admin Console 的“用户”里，点那个账户旁边的“不再允许…”。它的登录卡也会删除，Mac 账户和文件都不动。从下一次连接起生效；要让正在连接的人立刻断开，再点一次“应用设置…”。只剩一个人能连接时没有这个按钮。

  用 Platform SSO 对应的管理员不靠名单也能连接：要停用账户，或取消它的管理员身份。

## 9. 出问题时

先看 Admin Console 的“状态”和“用户”，它会说哪里不对、怎么办。

| 现象 | 可能的原因 |
|---|---|
| 客户端找不到 Mac | DNS 记录不对；Mac 在睡眠；重启后还没人输入文件保险箱密码；防火墙挡了 3389 |
| 本地认证时登录被拒绝 | 用户名要填 Mac 账户名，密码要填远程密码，不是 Mac 密码。同一个地址连错 5 次后要等 30 秒，再错就等得更久，最多 15 分钟，这期间会直接断开 |
| 用域账户登录被拒绝，反复要密码 | 客户端没有使用 Kerberos：改用 `mstsc /remoteGuard`，见第 7 步；用了 IP 地址；这个名字没填在“客户端用的名字”里，或填了之后没有重新加入；客户端连不到域控制器；客户端还留着旧票据（在 Windows 上运行 `klist purge`） |
| 检查说“找不到域的域控制器” | Mac 用的不是域的 DNS 服务器，或到不了 88 端口。也可以在“域控制器”里直接填 |
| 检查说“域不接受这台 Mac 的计算机账户” | 账户被删除、停用或重设过密码，或者 Mac 是从备份恢复的。点“重新加入…” |
| 检查说名字“不属于”计算机账户 | 域里另一个账户占着这个名字。确认它不再用，再点“重新加入…”，打开“移交过来” |
| 时钟相差超过 5 分钟 | 在“系统设置 → 通用 → 日期与时间”里打开自动设置 |
| “您不能使用这台 Mac” | 没有对应的 Mac 账户，或没有远程登录权限，见 5.2 |
| 每次都要输入 Mac 密码 | 没有登录卡或读卡器，见 5.4 |
| 没有画面，或不能操作 | 权限没给全，见 4.2。macOS 大版本更新后可能要重新给 |

日志在 `/Library/Logs/macrdp-main-service/`，时间是 UTC：

| 文件 | 内容 |
|---|---|
| `connection.log` | 连接和登录 |
| `manager.log` | 谁在用、换人、解锁 |
| `agent-<用户 ID>.log` | 那个人的桌面。`agent-0.log` 是登录界面 |

> 日志里有账户名、主机名，还可能有登录票据。公开贴出来之前先删掉这些内容。

## 10. 移除

先撤掉每个人的登录卡：

```bash
sudo "/Library/Application Support/macrdp-main-service/manager" card unpair ann
```

再在 Admin Console 的“服务”里点“移除…”（驱动也会一起移除），最后移除读卡器：

```bash
macrdp-kerberos/packaging/install-ifd-handler.sh --uninstall
```

日志会留下。不再用这台 Mac 时，把域里的 `MAC-RDP` 计算机账户也删掉。

## 参考

- [RDP 文件属性](https://learn.microsoft.com/en-us/azure/virtual-desktop/rdp-properties)
- 服务的结构：[server/README.md](../server/README.md)，[设计](main-service-design.zh.md)，[计算机账户](computer-account-design.zh.md)
