# Several users on one Mac

**Unfinished.** The front door below works in tests on Linux. It hasn't been tried on a Mac.

Each person has an Active Directory account and a Mac account. A client connects to the Mac's one address, and the
Active Directory account that it logs on with decides whose desktop it gets.

```
client ── TLS, Kerberos ──> macrdp --front-door ── session.sock ──> macrdp --session-socket
                            (root, port 3389)                       (one in each Mac account)
```

- **The front door** runs as root, and is the only one that reads the keytab. It logs the client on, looks up the
  Mac account, and passes the connection on. The login lockout and the audit log work there as they do without it.
- **Each account's server** runs in that person's login session and doesn't listen on the network. It takes clients
  from `~/Library/Application Support/macrdp/session.sock`, and only from root or the account itself.

## Privacy

- When a session ends, for whatever reason, that person's desktop is locked, and their programs go on running. This
  can't be turned off. If macOS doesn't lock, the Mac goes to its login window instead.
- After a dropped connection the client also comes back to the lock screen. Unlocking takes the Mac account's password.
- If the server itself crashes or is killed, nothing locks the desktop.
- While a session runs, the Mac's own screen shows it, unless **Black screens** (`--blank-mac-while-connected`) is on.

## At the Mac's login window

Tried on macOS 27: a server that launchd starts there (`LimitLoadToSessionType` `LoginWindow`) runs as root, has the
permissions already given to the app, and shows the login window to a client, who can click and type in it. It needs
`--no-clipboard`, because there is no clipboard before login.

- macOS asks there once whether the server may record the screen. Choose **Allow**. Only a device management profile
  can answer that beforehand.
- Questions that macOS asks for programs of the people logged in, such as access to the local network, show up there
  too, and whoever is at the login window can answer them.
- Some programs misbehave while their desktop is off the screen. Logitech G HUB kept taking the keyboard focus there;
  quitting it helps.

## Who may log on

`--users` names a file with one person per line. It must belong to root with mode 0600. Changes count from the next
logon.

```
# Active Directory user = Mac account
alice@EXAMPLE.COM = alice
bob@EXAMPLE.COM = bob
```

## Turning it on

```
sudo "/Applications/macOS RDP Server.app/Contents/Resources/front-door.sh" on <keytab> <list of users>
```

This copies the app, the keytab and the list to a folder that only root can read, starts the front door on port 3389,
and starts the server in every account at login. In accounts that are logged in already, run `start.sh`.

After an update of the app, or to change the list, run the copy of the script in that folder. Unlike the one in
/Applications, only root could have changed it, and it takes only an app of the same developer team as before:

```
sudo bash "/Library/Application Support/macOS RDP Server/front-door/front-door.sh" on <keytab> <list of users>
```

An app without a developer certificate needs `ANY_TEAM=1` after `sudo`. `front-door.sh off` removes all of it.

## Limits

- The person must be logged in to the Mac already. A client whose account has no server running is disconnected after
  the logon.
- Tried on macOS 27: a desktop that isn't on the Mac's own screen can be captured and gets the client's clicks, while
  another person uses the desktop on the screen. The keyboard, clipboard and sound there are still to be tried.
- Such a desktop has one display, with the size that macOS gave it. It can't get a virtual display of its own, because
  macOS gives that to the desktop on the screen.
- Touch acts as the mouse there. A virtual touch screen is tied to a display by the display's UUID, and macOS gave such
  a desktop a display with the same UUID as the one on the screen. In a test the fingers landed on the desktop on the
  screen. Whether it works with different UUIDs is to be tested (`--virtual-display-serial` for the server on the
  screen, `MACRDP_TOUCH_OFF_SCREEN=1` for the other).
- The server starts again when its desktop goes off the Mac's screen or comes back, to use the displays that it has
  there. The client connects again.
- One session at a time has the "Remote Audio" speaker and the microphone. The sound of a second one is captured
  instead, which may include what other people's programs play.
- Kerberos only, and no UDP.
- It can't be used together with the managed setting `AllowedUser`, which allows one person.
