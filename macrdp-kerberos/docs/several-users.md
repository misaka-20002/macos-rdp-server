# Several users on one Mac

**Unfinished.** Everything below works in tests on Linux, and its parts were tried one by one on a Mac. The whole
hasn't been tried on a Mac yet.

Each person has an Active Directory account and a Mac account. They use the Mac one at a time, as on Windows 10 and
11. A client connects to the Mac's one address, and the Active Directory account that it logs on with decides whose
desktop it gets.

```
client ── TLS, Kerberos ──> macrdp --front-door ──┬── session.sock ──> macrdp --session-socket, one in each account
                            (root, port 3389)     └── session.sock ──> the same at the Mac's login window (root)
```

- **The front door** runs as root, and is the only one that reads the keytab. It logs the client on, looks up the
  Mac account, and passes the connection on. The login lockout and the audit log work there as they do without it.
- **Each account's server** runs in that person's login session and doesn't listen on the network. It takes clients
  from `~/Library/Application Support/macrdp/session.sock`, and only from root or the account itself. Next to it is
  `control.sock`, where the front door asks it to give up the screen or to lock the desktop.
- **The server at the login window** is started by launchd whenever the Mac shows its login window.

## What a client gets

| The Mac's screen shows | The client gets |
|---|---|
| its person's desktop | that desktop |
| the login window | the login window; after the login, the desktop. With a [login card](login-card.md), only the desktop |
| another person's locked desktop | the same as at the login window. Nobody is asked, and no page shows |
| another person's desktop in use | a page that says so. If the person continues, the other one is asked |

- The person at the desktop has 30 seconds to answer. No answer is a yes, as on Windows. Return keeps the desktop,
  so nobody gives it away by typing.
- After a yes the Mac goes to its login window. The other person's connection ends, and their programs go on running.
- After each of these steps the client's connection breaks off once and the client connects again by itself, because
  a connection can't move from one server to another. The Remote Desktop client of Windows does that. One that
  doesn't has to be connected again by hand.
- mstsc takes about 10 seconds to connect again by itself, so after a page the front door tells it to do that now, as a
  Remote Desktop Connection Broker does. If a client can't cope with that, `--redirect-clients=false` after the files of
  `front-door.sh on` turns it off.
- Nothing but a person at the login window can open a desktop, so people type the password of their Mac account there,
  unless they have a [login card](login-card.md). That logs them in while the client still says that it is connecting,
  so it connects once and never sees the login window. It works for a desktop that is still running. Someone who
  isn't logged in yet types the password.
- macOS may ask something between a login and the desktop. The client gets to see that, and connects again when the
  desktop is there.
- macOS can't lock a session whose login stopped before the desktop. If no client has been there for a minute, or someone
  else wants the Mac, the front door ends it.
- An account's server starts at the login. If it doesn't answer for some seconds, for example because the person logged in
  before the front door was turned on, the front door starts it.
- If a Mac account was deleted while it was logged in, its login session goes on, and macOS gives its user ID to the next
  new account. The front door ends such a session, with everything open in it, before it logs in the person with that user
  ID, or if it is on the Mac's screen.
- Log an account out before you delete it, and give a new one a user ID that was never used (`sysadminctl -addUser` with
  `-UID`). On macOS 27.3.1, the first login to an account with the ID of a deleted one stopped before the desktop, because
  macOS couldn't unlock its keys. The same account with a new ID worked.

## Privacy

- When a session ends, for whatever reason, that person's desktop is locked, and their programs go on running. This
  can't be turned off. If macOS doesn't lock, the Mac goes to its login window instead. The front door also asks for the lock, in
  case the account's server is stuck.
- A desktop behind the login window opens only with its account's password, so it isn't locked as well. If the Mac
  can't switch to its login window, the desktop is locked and the other person is refused.
- A desktop that someone opened at the login window from a client is locked if no client comes for it in a minute, or
  within seconds if the client hung up while the login card logged in.
- After a dropped connection the client also comes back to the lock screen. Unlocking takes the Mac account's password or the
  login card.
- If the server itself crashes or is killed, nothing locks the desktop.
- While a session runs, the Mac's own screen shows it, unless **Black screens** (`--blank-mac-while-connected`) is on.

## At the Mac's login window

Tried on macOS 27: a server that launchd starts there (`LimitLoadToSessionType` `LoginWindow`) runs as root, has the
permissions already given to the app, and shows the login window to a client, who can click and type in it. It has no
clipboard, files or devices of the client.

- macOS asks there whether the server may record the screen. Do that once yourself after turning the front door on:
  choose **Login Window…** in the user menu, connect, and click **Allow**. Only a device management profile
  (`forceBypassScreenCaptureAlert`) can answer it beforehand. Whether macOS asks again later is to be seen.
- Questions that macOS asks for programs of the people logged in, such as access to the local network, show up there
  too, and whoever is at the login window can answer them.
- Some programs misbehave while their desktop is off the screen. Logitech G HUB kept taking the keyboard focus there;
  quitting it helps.

## Who may log on

As on Windows, a ticket says who the client is, and that person gets their own account if it may log on remotely:

1. **Whose account it is.** Platform SSO writes into a Mac account which user it belongs to. The front door looks for
   the client's Kerberos name there (`dscl . -list /Users AltSecurityIdentities`).
2. **Whether it may log on.** Administrators may, and members of the group `macrdp_remote_users`, also through a group
   in it. It is what "Remote Desktop Users" is on Windows. An account that is turned off may not.

Both are looked up at every logon. Others are told that they have no permission to log on remotely.

```
sudo dseditgroup -o edit -a alice -t user macrdp_remote_users   # add
sudo dseditgroup -o edit -d alice -t user macrdp_remote_users   # remove
```

A list is needed only for people whose Mac account isn't linked, or is linked to another name than the one in Active
Directory. `--users` names the file, which must belong to root with mode 0600. It comes before the links, changes count
from the next logon, and it doesn't give anyone the right to log on.

```
# Active Directory user = Mac account
bob@EXAMPLE.COM = bob
```

A server that isn't behind the front door still lets only the user log on that it was set up for.

## Turning it on

```
sudo "/Applications/macOS RDP Server.app/Contents/Resources/front-door.sh" on <keytab> [<list of users>]
```

This copies the app, the keytab and the list to a folder that only root can read, starts the front door on port 3389,
and starts the server in every account at login and at the login window. In accounts that are logged in already, run
`start.sh`.

After an update of the app, or to change the list, run the copy of the script in that folder. Unlike the one in
/Applications, only root could have changed it, and it takes only an app of the same developer team as before:

```
sudo bash "/Library/Application Support/macOS RDP Server/front-door/front-door.sh" on <keytab> [<list of users>]
```

An app without a developer certificate needs `ANY_TEAM=1` after `sudo`. `front-door.sh off` removes all of it except the certificate, so that clients still know the Mac the next time.

## Limits

- After a restart, a Mac with FileVault doesn't start any server before someone types a password at the Mac itself.
- Kerberos only, and no UDP.
- It can't be used together with the managed setting `AllowedUser`, which allows one person.

## Desktops off the Mac's screen

macOS can also run a desktop that isn't on the Mac's own screen. `--off-screen-desktops`, after the two files of
`front-door.sh on`, passes clients on to those too, so that people work at the same time, and nobody is asked. Apple's
license for macOS doesn't cover that for Windows PCs, and it is an experiment:

- The person must be logged in to the Mac already. Another client is disconnected after the logon.
- Tried on macOS 27: such a desktop can be captured and gets the client's clicks. The keyboard, clipboard and sound
  there are still to be tried.
- It has one display, with the size that macOS gave it. It can't get a virtual display of its own, because macOS gives
  that to the desktop on the screen.
- Touch acts as the mouse there. A virtual touch screen is tied to a display by the display's UUID, and macOS gave such
  a desktop a display with the same UUID as the one on the screen. In a test the fingers landed on the desktop on the
  screen. Whether it works with different UUIDs is to be tested (`--virtual-display-serial` for the server on the
  screen, `MACRDP_TOUCH_OFF_SCREEN=1` for the other).
- The server starts again when its desktop goes off the Mac's screen or comes back, to use the displays that it has
  there. The client connects again.
- One session at a time has the "Remote Audio" speaker and the microphone. The sound of a second one is captured
  instead, which may include what other people's programs play.
