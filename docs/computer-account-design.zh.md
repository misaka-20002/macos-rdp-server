# 计算机账户方案

状态：已经写好，并在真实的 Windows 域里用上了：Admin Console 用管理员的登录加入，mstsc（`/remoteGuard`）用这个账户登录并进入桌面。确定后再译成英文。

目标：不再需要在 AD 里手工建服务账户、运行 `ktpass`、传 keytab。Mac 在 AD 里是一台普通的计算机，和 Windows 主机一样；密钥只在 Mac 上，自己定期更换。

**macOS 本身不加入域。** 用计算机账户的只有连接服务。登录窗口、本地账户、Platform SSO、`/etc/krb5.keytab` 和系统钥匙串都不碰。

用域账户登录时，这是唯一的方式（不用域的“本地认证”不需要它）。以前的服务账户和 keytab 不再支持，也没有退回去的办法。

## 为什么不让 macOS 加入域

- 加入域会改登录窗口：默认去所有域里验证账户，域管理员也可以成为 Mac 的管理员（[Apple](https://support.apple.com/guide/directory-utility/configure-domain-access-diru11f4f748/mac)）。
- 开着“共享设备密钥”的 Platform SSO 和依赖本地 AD 的登录窗口不能一起用（[微软](https://learn.microsoft.com/en-us/entra/identity/devices/troubleshoot-macos-platform-single-sign-on-extension)）。
- 我们只需要一个密钥，不需要目录服务。

## 参考 Linux 的做法

Linux 上的 Samba（`net ads join`）、[adcli](https://gitlab.freedesktop.org/realmd/adcli) 和 [msktutil](https://manpages.ubuntu.com/manpages/noble/man1/msktutil.1.html) 早就这样做：不改系统登录，只管一个计算机账户和它的密钥。流程照它们的来：

| 它们怎么做 | 这里 |
|---|---|
| 管理员先建好账户，给一次性密码；电脑用它登录，再换成随机密码（adcli 的 `--one-time-password`） | 一样 |
| 用计算机账户自己的身份，经 `kadmin/changepw` 换密码 | 一样 |
| 换密码报错后，再用新密码试一次：可能其实已经换成了 | 一样 |
| 留着旧密钥，已经发出的票据还能用；每 30 天换一次 | 一样 |
| 用管理员的账户直接在 AD 里建计算机账户（`net ads join`） | 一样，用 macOS 自带的 `kinit` 和 `ldapmodify` |
| 经 LDAP 改 SPN 和其他属性 | 一样 |

代码不照搬：它们依赖 MIT Kerberos 和 LDAP 的库；Samba 和 msktutil 是 GPL，adcli 是 LGPL，而用到的 `sspi-kerberos` 是 MIT/Apache-2.0，不能放进它们的代码。换密码的协议 `sspi-kerberos` 里已经有了。也不直接叫用 msktutil：用户要另装 Homebrew 的包。

## 用起来应该是什么样

管理员在 Admin Console 的“登录”里填三项：Mac 的名字（`mac.example.com`）、域（`EXAMPLE.COM`）、计算机账户的短名（最多 15 个字符，默认取自 Mac 的名字）。

再输入一个能把电脑加入域的账户和它的密码，点“加入”。和 Windows 加入域一样，剩下的自动完成：

1. `server/domain.sh` 用这个账户登录域，建好计算机账户，给它一个随机的一次性密码。名字没有人用就写上 SPN；有人用就说明是谁，不动它。
2. 服务用一次性密码登录，马上换成只有自己知道的随机密码。
3. 窗口显示“已加入 EXAMPLE.COM”。之后不用再管。

不想在 Mac 上输入高权限密码的人，可以让窗口生成一条 PowerShell 命令，在域控制器上运行，再点“继续…”（第一次安装时是“安装…”）：

```powershell
New-ADComputer -Name MAC-RDP -SAMAccountName 'MAC-RDP$' -DNSHostName mac.example.com -ServicePrincipalNames 'TERMSRV/mac.example.com','TERMSRV/mac' -KerberosEncryptionType AES256 -Enabled $true -AccountPassword (ConvertTo-SecureString '<一次性密码>' -AsPlainText -Force)
```

| 情况 | 看到的 |
|---|---|
| 命令还没运行，或还没同步到这台域控制器 | “域里还没有这个账户”，可以再点一次 |
| 名字已经被别的账户用了 | 说明是哪个名字、在谁那里。选“移交过来”再加入一次 |
| 换密码失败 | 现在的密码继续用，检查里有黄色提示和原因 |
| 账户被删、停用或重设过密码 | 检查里有红叉和“重新加入…” |

## 必须一直成立的规则

1. **任何时候断电或断网，都不会丢掉仍然有效的密码。** 新密码先写到磁盘，再发给域控制器；确认能用新密码登录之后，才删旧的。
2. 随机密码只写在 Mac 上只有服务账户和 root 能读的文件里。不进日志，也不出现在命令行参数里。
3. 更换密码不打断正在用的人。
4. 一个名字的 SPN 在域里只能属于一个账户。加入时不动别人的 SPN；只有选了“移交过来”才动，并且加不上就还回去。
5. 域里已有同名账户时，只有它登记的就是这台 Mac 的名字才接手，不会顶掉别的电脑。

## 怎么做

### 存什么

`private/computer`，属于 `_macrdp`，权限 0600，整个写好再改名替换：

| 内容 | 用途 |
|---|---|
| 域、短名、Mac 的名字 | 登录和核对票据 |
| 现在的密码 | 向域控制器领自己的票（mstsc 的“用户对用户”方式）。登录名是 `MAC-RDP$`：AD 不接受用 SPN 登录 |
| 正在换的新密码 | 只在更换过程中有 |
| 上一个密码，和它的更换时间 | 还没过期的旧票据是用它加密的，留 24 小时 |

存密码而不是只存密钥，因为换密码的协议要用旧密码；密钥由密码和域控制器给的 salt 算出来。

### 换密码

协议是 Kerberos 的改密码服务（RFC 3244，端口 464），`sspi-kerberos` 里已经有客户端代码。

```
生成随机密码 → 写入“正在换的” → 发给域控制器 → 用新密码领票
      领到：新密码成为现在的，旧的成为上一个
      没领到，旧密码还能用：保留两个，过一会儿再试
      服务中途重启：先试“正在换的”，再试现在的，哪个能用就用哪个
```

- 加入时立刻换一次，之后每 30 天一次，和 Windows 一样。
- 域控制器之间同步要时间，所以一次加入或更换里的所有步骤都找同一台域控制器。被拒绝的新密码不丢掉，下次还发同一个：也许已经有一台收下了。
- 随机密码用 64 个可打印 ASCII 字符。

### 谁来做

连接服务。它已经负责 Kerberos，也只有它连网络；主管不碰网络的规则不变。代价是：连接服务若被攻破，攻击者还能改掉这个密码。管理员重设账户就能收回。

### 改了哪些地方

| 部分 | 改了什么 |
|---|---|
| `sspi-kerberos` | 用 `MAC-RDP$` 这样的计算机账户登录；同一个服务名可以有两个密钥；让外面能用 salt 算出密钥 |
| `server/connection` | 新文件 `computer.rs`：读写状态、加入、更换。登录配置能在运行中替换，只影响新连接 |
| `server/link`、`server/manager` | 检查里多了几条：是否已加入、上次更换的时间、失败原因 |
| `server/service.sh` | `join` 和 `on --computer`。一次性密码经由 0600 的文件传递，由 `_macrdp` 账户运行 `connection join` 去试，成功才换 |
| `server/domain.sh` | 用管理员的登录建账户、设一次性密码、移交名字 |
| `server/setup` | 加入、生成命令、“继续”和“重新加入…” |
| `docs/setup-guide*.md` | 只讲这种方式 |

`macrdp-kerberos` 没有改。

## 安全

- 加入时输入的管理员密码只经过标准输入交给 `kinit`，不写入磁盘、日志和命令行参数，也不给 root。换来的票据只有 10 分钟，放在自己的临时文件夹里，用完就删，不影响这个人自己的票据。
- 设置密码的连接由 Kerberos 加密；没有加密就不发送。
- 拿到这个密码的人可以冒充任何域用户登录**这台 Mac**。它还是一个普通计算机账户，有“域计算机”组的读取权限，所以不要给它别的权限。
- 一次性密码会出现在剪贴板和域控制器的 PowerShell 记录里。服务换掉它之后就没用了；窗口要说清楚：运行完命令马上点“继续…”。原来打算 24 小时没有继续就提醒管理员删掉账户重来，这个提醒没有做。
- 从备份恢复的 Mac 可能带着过期的密码，要重新加入。

## 不在这次范围

- 不用 AD（Entra Kerberos）。现在的预览版仍要从 AD 同步密钥。
