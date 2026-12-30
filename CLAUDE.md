# macOS RDP Server

让 Mac 像一台普通的 Windows 远程桌面主机：几个人各用自己的域账户，用 mstsc 连接，进入各自的桌面，一次一个人。

- **新功能只写在 `server/`**。`macrdp-kerberos/` 里的单人服务不再加功能；新服务用它的一部分代码，并把它的驱动编译进自己的应用，但不认识它的服务，也没有退回它的办法。
- `ironrdp-kerberos/`、`sspi-kerberos/` 来自上游，改之前看各自的 `CLAUDE.md`。`macrdp-kerberos/CLAUDE.md` 里的发布和安装步骤是上游的，不适用。
- 不要在 `macrdp-kerberos/` 或 `server/` 运行 `cargo fmt`：现有代码不是那样排的。
- 每个可选设备（声音、剪贴板、驱动器……）各自启动、各自失败，不能拖垮连接。
- 设计：`docs/main-service-design.zh.md`、`docs/computer-account-design.zh.md`；安全：`docs/SECURITY.md`。

## 检查
- `server/`：`cargo test --locked --workspace`；改变行为后用 `verify` 技能。
- `macrdp-kerberos/`：`cargo test --locked --bin macrdp`。
- `sspi-kerberos/`、`ironrdp-kerberos/`：在改过的那个里运行 `cargo test`。
- Mac 桌面、触摸和真的 mstsc 由用户测试。

## 绝对不要自己做
- 推送 `main`、强制推送或改写历史。
- 重启 Mac 或让它睡眠：硬盘加密，重启后没有人在旁边输密码就再也连不上。
- 停止或替换 3389 上的服务：那是用户进入 Mac 的唯一途径。也不动 `/Applications` 里的应用，驱动在里面。
- 读取、复制或提交密钥：keytab、计算机账户的密码文件、登录卡、PIN、证书私钥。
- 仓库是公开的：不要写入真实的域名、账户、IP 或日志内容，例子用 `EXAMPLE.COM`。
