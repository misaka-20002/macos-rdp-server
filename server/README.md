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
| `agent` | One in each login session and one at the login window: the desktop as H.264, keyboard, mouse, clipboard, sound, the client's drives as volumes and its printers as print queues, its microphone, camera and authenticator, the question to the person there, locking. Doesn't speak RDP. Shares macrdp's code by path and by two links in `agent/src` |
| `link` | What they say to each other |
| `setup` | The window for all of the Mac: installs and updates, shows the check with a button for what it can put right, lets people in. `service.sh` does the work |
| `clip` | Between the clipboard messages of `link` and IronRDP's clipboard channel, for the service and the agent |

Clipboard, sound, drives, printers, microphone, camera and authenticator belong to the desktop that the client sees (`connection/src/devices.rs`). While it sees a page, the
client's clipboard holds nothing of the Mac. The login window has none of them. The sound comes from the installed app's
"Remote Audio" speaker, or else is captured from macOS. One of them failing leaves the rest as it was.

Before an agent makes a display for a client, it ends the installed server of the same person, whose display would be in
the way. Connecting to the front door starts that one again.

An agent sends pictures only while the manager's permit and the connection service's wish have the same number. It locks
its desktop by itself if the manager goes away. The manager and the service take only programs of the same developer
team, each in the account that it belongs to.

The manager also checks the whole setup (`manager/src/check.rs`): the connection service gets a ticket from the domain
with the keytab, as a logon does, the agents say what macOS allows them, and the manager looks at the accounts and the
Mac itself. The setup window and `trial.sh check` show it.

`cargo test` runs on Linux too; `connection/src/tests.rs` lets two real clients take a pretended Mac from each other 10
times. On a Mac:

```
./trial.sh build
open "target/main-service/macOS RDP Setup.app"
```

or, without the window:

```
sudo ./trial.sh on --names mac.example.com     # port 3393, beside the installed server
./trial.sh check         # for administrators: says what works, and what to do about the rest
sudo ./trial.sh take     # port 3389 instead of the front door; "back" undoes it
sudo ./trial.sh off
```

`take`, also in the window, puts the front door away without deleting anything of it. If nobody gets to a desktop in the
next 10 minutes, or a step fails, the front door comes back by itself, so that the Mac can't be lost from afar.

An update keeps the port, the names, the keytab, the certificate and the list of users. The first installation takes the
keytab and the users of the front door of `../macrdp-kerberos`, if there is one and no other keytab is chosen. The
virtual display is Apple's undocumented `CGVirtualDisplay`, as in other programs of this kind: macOS has no public one.
