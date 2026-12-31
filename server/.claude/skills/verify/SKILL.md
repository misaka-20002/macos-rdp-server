---
name: verify
description: 通过实际运行 macOS RDP Server 的多人服务（server/）并尝试弄坏它来检查改动。改变应用行为后、提交之前使用；只改文档或测试时不用。
---

在可以丢弃的 Linux 容器里用 root 运行，路径从 `server/` 算起。**不要在 Mac 上运行，也不要碰 3389。** 测试域、账户和密码都是临时的。
缺程序时：`apt-get install -y samba-ad-dc winbind freerdp3-x11 xvfb xdotool imagemagick`。

1. **启动**：`.claude/skills/verify/try.sh start`。要看到 `changed the password of the computer account`、`joined; the name is the account's` 和 `ready`。
2. **操作**：`try.sh connect bob`（登录得了，但在 Mac 上没有账户）。用 Read 打开它给出的图片：中间要有一张带一个按钮的浅色卡片（Linux 上没有字）；按 Esc 后客户端要断开。再 `try.sh connect alice 18`：约 15 秒后要出现同样的卡片（她的桌面永远不会来）。只要改动涉及别的操作，就也操作一次。
3. **尝试弄坏**，至少做和改动有关的：
   - `connect bob 3 /sec:tls`：不走 NLA，必须被拒绝（`HYBRID_REQUIRED`）。
   - `connect bob 3 /p:wrong`：必须登录失败。
   - `restart` 再 `connect bob`：用自己存的新密码，还要能登录。
   - 同时运行 `connect alice 18` 和 `connect bob`：bob 只能看到自己的“没有权限”页（`log` 里的 `NoRight`）。
   - 改了加入域或登录密钥时：`other` 后 `connect bob` 要登录不了；`join` 要说出名字在 `svc-mac` 那里；`join --take yes` 后等 20 秒，`connect bob` 又能登录。期间一直连着的 `connect alice 60` 不能断。
   - 改了登录时，也试没有域的登录：`local` 后 `connect bob 3 '/auth-pkg-list:kerberos,ntlm'`（客户端先提 Kerberos，再退到 NTLM，像 mstsc）和 `connect bob 3 '/auth-pkg-list:!kerberos,!u2u'` 都要能登录；`connect alice 3 /p:Bob-trial-one` 必须失败；连错 5 次后，正确的密码也要等 30 秒。之后 `start` 的服务对 `/auth-pkg-list:!kerberos,!u2u` 必须仍然拒绝。
   - 向 3394 端口发一段乱码，再 `connect bob`：服务要还在。
4. **停止**：`try.sh stop`，失败时也要停。

报告实际运行了什么、看到了什么，附命令输出和图片，不能只写“测试通过”。启动不了就给出错误。
这里验证不了：Mac 桌面、触摸、声音、换人时的锁屏，以及真的 mstsc（见根目录 `CLAUDE.md`）。这个版本为了 FreeRDP 少查一个编号（`verify` 开关），所以那处检查只有 `sspi-kerberos` 的测试能守住。
