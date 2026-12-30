# The server for several people

To set it up, see the [setup guide](../docs/setup-guide.md) ([中文](../docs/setup-guide.zh.md)). This page is for
developers. It follows [the design](../docs/main-service-design.zh.md): several people share the Mac, each with their own
desktop, one at a time. Whoever comes sees a page, asks for the Mac if someone uses it, and gets to their desktop in the
same connection. The desktop has the size of the client's window. Picture, keyboard, mouse, touch screen,
clipboard (with files), sound, the client's drives, printers, microphone, camera and authenticator.

| Folder | What it is |
| --- | --- |
| `connection` | Has the clients' connections and speaks RDP, in an account of its own. Shows a page, or the desktop of an agent. Decides nothing |
| `manager` | Knows who uses the Mac and decides who is next: `turns.rs`, which does nothing by itself and is tested on a simulated Mac. Runs as root, without network |
| `agent` | One in each login session and one at the login window: the desktop as H.264 and still text without loss, keyboard, mouse, clipboard, sound, the client's drives as volumes and its printers as print queues, its microphone, camera and authenticator, the question to the person there, locking. Doesn't speak RDP. Shares macrdp's code by path and by two links in `agent/src` |
| `link` | What they say to each other |
| `setup` | The two apps. **macOS RDP Admin Console** is for all of the Mac: installs and updates, shows the check with a button for what it can put right, joins the domain (`domain.sh`) or changes to remote passwords, lets people in. `service.sh` does the work. **macOS RDP** is for each person: their shortcuts and wheel, and what macOS allows. It has the App ID of the agent, so macOS shows the capture and the permissions under its name, and both have the same preferences (`agent/src/choices.rs`). The drivers are in it |
| `clip` | Between the clipboard messages of `link` and IronRDP's clipboard channel, for the service and the agent |

Clipboard, sound, drives, printers, microphone, camera and authenticator belong to the desktop that the client sees (`connection/src/devices.rs`). The client's
microphone and camera are on only while an app on the Mac uses the Mac's (`agent/src/recorders.rs`). While it sees a page, the
client's clipboard holds nothing of the Mac. The login window has none of them. The sound comes from the
"Remote Audio" speaker, or else is captured from macOS. One of them failing leaves the rest as it was.

An agent sends pictures only while the manager's permit and the connection service's wish have the same number. It locks
its desktop by itself if the manager goes away. The manager and the service take only programs signed by the same
developer team, or with the same certificate if people made it on their own, each in the account that it belongs to.

People log on with Kerberos (`connection/src/domain.rs`), or without a domain with a remote password and NTLM
(`connection/src/local.rs`): `service.sh on --logon local` and `service.sh password <Mac account>`, or the switch in the Admin
Console. The service never takes both.

The manager also checks the whole setup (`manager/src/check.rs`): the connection service gets a ticket from the domain
with the Mac's computer account, as a logon does, the agents say what macOS allows them, and the manager looks at the accounts and the
Mac itself. The Admin Console and `trial.sh check` show it.

`cargo test` runs on Linux too; `connection/src/tests.rs` lets two real clients take a pretended Mac from each other 10
times. On a Mac:

```
./trial.sh build
open "target/main-service/macOS RDP Admin Console.app"
```

or, without the window:

```
sudo ./trial.sh on --computer account.json --names mac.example.com     # service.sh says what is in the file
./trial.sh check         # for administrators: says what works, and what to do about the rest
sudo ./trial.sh off
```

Releases have no programs, only `get.sh`: it gets the source of the release, makes a certificate if there is no Apple one,
builds and opens the Admin Console. A pushed tag `v<version in Cargo.toml>` makes a draft of one
(`.github/workflows/release.yml`).

`NOTARY_PROFILE=<name> ./trial.sh package` makes a disk image of the Admin Console for other Macs, without the drivers
(not tried yet). It publishes nothing.

An update keeps the port, the names, the computer account, the certificate and the list of users. The
virtual display is Apple's undocumented `CGVirtualDisplay`, as in other programs of this kind: macOS has no public one.
